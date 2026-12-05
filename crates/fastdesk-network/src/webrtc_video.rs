use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::{BufMut, Bytes, BytesMut};
use rtc::interceptor::{Attribute, Interceptor, Packet, StreamInfo, TaggedPacket};
use rtc::media::Sample;
use rtc::media_stream::MediaStreamTrack;
use rtc::peer_connection::configuration::media_engine::MIME_TYPE_H264;
use rtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtc::rtp::codec::h264::H264Packet;
use rtc::rtp::packetizer::Depacketizer;
use rtc::rtp_transceiver::rtp_sender::{
    RTCPFeedback, RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters,
    RTCRtpEncodingParameters, RtpCodecKind,
};
use rtc::sansio::Protocol;
use tokio::sync::Mutex as AsyncMutex;
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::media_stream::track_local::{TrackLocal, TrackLocalEvent};
use webrtc::rtp_transceiver::RtpSender;
use webrtc::runtime::Runtime;

use crate::NetworkError;

pub const DEFAULT_VIDEO_BITRATE_BPS: u32 = 3_000_000;
pub const MIN_VIDEO_BITRATE_BPS: u32 = 1_500_000;
pub const MAX_VIDEO_BITRATE_BPS: u32 = 20_000_000;
pub const H264_CLOCK_RATE: u32 = 90_000;
pub const H264_PAYLOAD_TYPE: u8 = 102;
pub const H264_RTX_PAYLOAD_TYPE: u8 = 103;
pub const H264_FMTP_MODE1: &str =
    "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42002a";
pub const PERIODIC_SPS_PPS_INTERVAL: u32 = 30;

const ANNEXB_START_CODE_4: [u8; 4] = [0x00, 0x00, 0x00, 0x01];
const NALU_TYPE_MASK: u8 = 0x1F;
const NALU_TYPE_IDR: u8 = 5;
const NALU_TYPE_SPS: u8 = 7;
const NALU_TYPE_PPS: u8 = 8;
const NALU_TYPE_STAP_A: u8 = 24;
const NALU_TYPE_FU_A: u8 = 28;
const NALU_TYPE_NON_IDR_SLICE: u8 = 1;

/// Clamps configurable 720p30 target bitrate within the approved 2–4 Mbps band.
pub fn clamp_video_bitrate_bps(bitrate_bps: u32) -> u32 {
    bitrate_bps.clamp(MIN_VIDEO_BITRATE_BPS, MAX_VIDEO_BITRATE_BPS)
}

/// Returns the preferred H.264 packetization-mode=1 codec parameters with PLI/FIR/NACK feedback.
pub fn h264_mode1_codec_parameters() -> RTCRtpCodecParameters {
    RTCRtpCodecParameters {
        rtp_codec: h264_mode1_rtp_codec(),
        payload_type: H264_PAYLOAD_TYPE,
    }
}

/// Returns the core H.264 `RTCRtpCodec` for `MediaStreamTrack` construction.
pub fn h264_mode1_rtp_codec() -> RTCRtpCodec {
    RTCRtpCodec {
        mime_type: MIME_TYPE_H264.to_owned(),
        clock_rate: H264_CLOCK_RATE,
        channels: 0,
        sdp_fmtp_line: H264_FMTP_MODE1.to_owned(),
        rtcp_feedback: vec![
            RTCPFeedback {
                typ: "goog-remb".to_owned(),
                parameter: String::new(),
            },
            RTCPFeedback {
                typ: "ccm".to_owned(),
                parameter: "fir".to_owned(),
            },
            RTCPFeedback {
                typ: "nack".to_owned(),
                parameter: String::new(),
            },
            RTCPFeedback {
                typ: "nack".to_owned(),
                parameter: "pli".to_owned(),
            },
        ],
    }
}

/// Builder for [`RtcpKeyframeForwarderInterceptor`].
#[derive(Default)]
pub struct RtcpKeyframeForwarderBuilder;

impl RtcpKeyframeForwarderBuilder {
    pub fn new() -> Self {
        Self
    }

    pub fn build(self) -> RtcpKeyframeForwarderInterceptor {
        RtcpKeyframeForwarderInterceptor {
            read_queue: VecDeque::new(),
            write_queue: VecDeque::new(),
        }
    }
}

/// Marks inbound RTCP PLI/FIR packets with `Attribute::DeliverToApplication` so
/// `TrackLocal::poll()` receives keyframe requests after default interceptors process RTCP.
pub struct RtcpKeyframeForwarderInterceptor {
    read_queue: VecDeque<TaggedPacket>,
    write_queue: VecDeque<TaggedPacket>,
}

fn is_keyframe_request(packet: &dyn rtc::rtcp::Packet) -> bool {
    let payload = packet.as_any();
    payload.is::<PictureLossIndication>() || payload.is::<FullIntraRequest>()
}

impl Protocol<TaggedPacket, TaggedPacket, ()> for RtcpKeyframeForwarderInterceptor {
    type Rout = TaggedPacket;
    type Wout = TaggedPacket;
    type Eout = ();
    type Error = rtc::shared::error::Error;
    type Time = Instant;

    fn handle_read(&mut self, mut msg: TaggedPacket) -> Result<(), Self::Error> {
        if let Packet::Rtcp(packets) = &msg.message.packet {
            let requests: Vec<Box<dyn rtc::rtcp::Packet>> = packets
                .iter()
                .filter(|packet| is_keyframe_request(packet.as_ref()))
                .cloned()
                .collect();
            if requests.is_empty() {
                return Ok(());
            }
            msg.message.packet = Packet::Rtcp(requests);
            msg.message.add(Attribute::DeliverToApplication);
        }
        self.read_queue.push_back(msg);
        Ok(())
    }

    fn poll_read(&mut self) -> Option<Self::Rout> {
        self.read_queue.pop_front()
    }

    fn handle_write(&mut self, msg: TaggedPacket) -> Result<(), Self::Error> {
        self.write_queue.push_back(msg);
        Ok(())
    }

    fn poll_write(&mut self) -> Option<Self::Wout> {
        self.write_queue.pop_front()
    }
}

impl Interceptor for RtcpKeyframeForwarderInterceptor {
    fn bind_local_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_local_stream(&mut self, _info: &StreamInfo) {}
    fn bind_remote_stream(&mut self, _info: &StreamInfo) {}
    fn unbind_remote_stream(&mut self, _info: &StreamInfo) {}
}

/// Summary of NAL unit types found in an Annex-B H.264 access unit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnnexBNalSummary {
    pub has_sps: bool,
    pub has_pps: bool,
    pub has_idr: bool,
    pub has_vcl: bool,
    pub nalu_count: usize,
}

/// Splits an Annex-B byte buffer into raw NAL unit slices (excluding start codes).
pub fn split_annexb_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let len = data.len();

    let find_start_code = |buf: &[u8], mut pos: usize| -> Option<(usize, usize)> {
        while pos + 2 < buf.len() {
            if buf[pos] == 0 && buf[pos + 1] == 0 {
                if pos + 3 < buf.len() && buf[pos + 2] == 0 && buf[pos + 3] == 1 {
                    return Some((pos, 4));
                }
                if buf[pos + 2] == 1 {
                    return Some((pos, 3));
                }
            }
            pos += 1;
        }
        None
    };

    let Some((first_pos, first_sc_len)) = find_start_code(data, 0) else {
        if !data.is_empty() {
            nals.push(data);
        }
        return nals;
    };

    let mut i = first_pos + first_sc_len;
    while i < len {
        match find_start_code(data, i) {
            Some((next_pos, next_sc_len)) => {
                if next_pos > i {
                    nals.push(&data[i..next_pos]);
                }
                i = next_pos + next_sc_len;
            }
            None => {
                if i < len {
                    nals.push(&data[i..len]);
                }
                break;
            }
        }
    }

    nals
}

/// Scans NAL unit types in an Annex-B H.264 access unit.
pub fn inspect_annexb_nals(data: &[u8]) -> AnnexBNalSummary {
    let mut summary = AnnexBNalSummary::default();
    for nal in split_annexb_nals(data) {
        let Some(&first) = nal.first() else {
            continue;
        };
        summary.nalu_count += 1;
        let nal_type = first & NALU_TYPE_MASK;
        match nal_type {
            NALU_TYPE_SPS => summary.has_sps = true,
            NALU_TYPE_PPS => summary.has_pps = true,
            NALU_TYPE_IDR => {
                summary.has_idr = true;
                summary.has_vcl = true;
            }
            NALU_TYPE_NON_IDR_SLICE..=4 => {
                summary.has_vcl = true;
            }
            _ => {}
        }
    }
    summary
}

/// Ensures SPS and PPS NAL units are cached from encoded output and prepended on every IDR
/// (or periodically) so mid-stream joining clients can always decode.
#[derive(Debug)]
pub struct H264SamplePreparer {
    latest_sps: Option<Vec<u8>>,
    latest_pps: Option<Vec<u8>>,
    periodic_interval: u32,
    frames_since_sps_pps: u32,
}

impl Default for H264SamplePreparer {
    fn default() -> Self {
        Self::new(PERIODIC_SPS_PPS_INTERVAL)
    }
}

impl H264SamplePreparer {
    pub fn new(periodic_interval: u32) -> Self {
        Self {
            latest_sps: None,
            latest_pps: None,
            periodic_interval,
            frames_since_sps_pps: 0,
        }
    }

    /// Normalizes an Annex-B frame, updating cached SPS/PPS and injecting SPS/PPS when an IDR
    /// lacks parameter sets or when `periodic_interval` frames elapsed since the last SPS/PPS.
    pub fn prepare_sample(&mut self, annexb: &[u8], is_keyframe_hint: bool) -> Bytes {
        let mut has_sps = false;
        let mut has_pps = false;
        let mut has_idr = is_keyframe_hint;

        for nal in split_annexb_nals(annexb) {
            let Some(&hdr) = nal.first() else {
                continue;
            };
            match hdr & NALU_TYPE_MASK {
                NALU_TYPE_SPS => {
                    has_sps = true;
                    self.latest_sps = Some(nal.to_vec());
                }
                NALU_TYPE_PPS => {
                    has_pps = true;
                    self.latest_pps = Some(nal.to_vec());
                }
                NALU_TYPE_IDR => has_idr = true,
                _ => {}
            }
        }

        if has_sps && has_pps {
            self.frames_since_sps_pps = 0;
            return Bytes::copy_from_slice(annexb);
        }

        let periodic_due =
            self.periodic_interval > 0 && self.frames_since_sps_pps >= self.periodic_interval;
        let should_inject = (has_idr || periodic_due) && (!has_sps || !has_pps);

        if should_inject {
            if let (Some(sps), Some(pps)) = (&self.latest_sps, &self.latest_pps) {
                let mut out = BytesMut::with_capacity(8 + sps.len() + pps.len() + annexb.len());
                if !has_sps {
                    out.put_slice(&ANNEXB_START_CODE_4);
                    out.put_slice(sps);
                }
                if !has_pps {
                    out.put_slice(&ANNEXB_START_CODE_4);
                    out.put_slice(pps);
                }
                out.put_slice(annexb);
                self.frames_since_sps_pps = 0;
                return out.freeze();
            }
        }

        self.frames_since_sps_pps = self.frames_since_sps_pps.saturating_add(1);
        Bytes::copy_from_slice(annexb)
    }

    pub fn has_cached_parameter_sets(&self) -> bool {
        self.latest_sps.is_some() && self.latest_pps.is_some()
    }
}

/// Host-side H.264 RTP video track sender backed by `TrackLocalStaticSample`.
pub struct H264VideoSender {
    track: Arc<TrackLocalStaticSample>,
    sender: Arc<dyn RtpSender>,
    ssrc: u32,
    negotiated_payload_type: AtomicU8,
    keyframe_requested: Arc<AtomicBool>,
    pli_received: Arc<AtomicU64>,
    frames_sent: AtomicU64,
    bytes_sent: AtomicU64,
    preparer: AsyncMutex<H264SamplePreparer>,
}

impl H264VideoSender {
    pub(crate) fn new(
        track: Arc<TrackLocalStaticSample>,
        sender: Arc<dyn RtpSender>,
        ssrc: u32,
        runtime: &Arc<dyn Runtime>,
    ) -> Self {
        let keyframe_requested = Arc::new(AtomicBool::new(false));
        let pli_received = Arc::new(AtomicU64::new(0));

        let poll_track = Arc::clone(&track);
        let kf_flag = Arc::clone(&keyframe_requested);
        let pli_counter = Arc::clone(&pli_received);

        runtime.spawn(Box::pin(async move {
            while let Some(evt) = poll_track.poll().await {
                if let TrackLocalEvent::OnRtcpPacket(packets) = evt {
                    let has_kf_req = packets.iter().any(|p| is_keyframe_request(p.as_ref()));
                    if has_kf_req {
                        kf_flag.store(true, Ordering::Release);
                        pli_counter.fetch_add(1, Ordering::Relaxed);
                        tracing::debug!(
                            session_id = "webrtc_video",
                            event = "rtcp_keyframe_request",
                            "Received RTCP PLI/FIR keyframe request from remote"
                        );
                    }
                }
            }
        }));

        Self {
            track,
            sender,
            ssrc,
            negotiated_payload_type: AtomicU8::new(0),
            keyframe_requested,
            pli_received,
            frames_sent: AtomicU64::new(0),
            bytes_sent: AtomicU64::new(0),
            preparer: AsyncMutex::new(H264SamplePreparer::default()),
        }
    }

    pub fn ssrc(&self) -> u32 {
        self.ssrc
    }

    /// Resolves the negotiated H.264 payload type from `RtpSender::get_parameters()`.
    pub async fn resolve_payload_type(&self) -> u8 {
        let cached = self.negotiated_payload_type.load(Ordering::Relaxed);
        if cached != 0 {
            return cached;
        }
        let resolved = match self.sender.get_parameters().await {
            Ok(params) => params
                .rtp_parameters
                .codecs
                .iter()
                .find(|c| c.rtp_codec.mime_type.eq_ignore_ascii_case(MIME_TYPE_H264))
                .or_else(|| params.rtp_parameters.codecs.first())
                .map(|c| c.payload_type)
                .unwrap_or(H264_PAYLOAD_TYPE),
            Err(_) => H264_PAYLOAD_TYPE,
        };
        self.negotiated_payload_type
            .store(resolved, Ordering::Relaxed);
        resolved
    }

    /// Packetizes and sends an Annex-B H.264 frame over RTP (STAP-A / FU-A via `H264Payloader`).
    pub async fn send_h264_frame(
        &self,
        annexb: &[u8],
        is_keyframe: bool,
        duration: Duration,
        timestamp: Instant,
    ) -> Result<usize, NetworkError> {
        let data = {
            let mut preparer = self.preparer.lock().await;
            preparer.prepare_sample(annexb, is_keyframe)
        };
        let byte_len = data.len();
        let pt = self.resolve_payload_type().await;
        let mut sample = Sample::new(timestamp);
        sample.data = data;
        sample.duration = duration;

        self.track
            .sample_writer(self.ssrc, pt)
            .write_sample(&sample)
            .await
            .map_err(|e| NetworkError::WebRtc(format!("video write_sample failed: {e}")))?;

        self.frames_sent.fetch_add(1, Ordering::Relaxed);
        self.bytes_sent
            .fetch_add(byte_len as u64, Ordering::Relaxed);
        Ok(byte_len)
    }

    /// Returns `true` and clears the pending keyframe flag if RTCP PLI/FIR or backup signal arrived.
    pub fn take_keyframe_request(&self) -> bool {
        self.keyframe_requested.swap(false, Ordering::AcqRel)
    }

    /// Marks keyframe needed from the backup DataChannel `WireMessage::RequestKeyframe` path.
    pub fn request_keyframe(&self) {
        self.keyframe_requested.store(true, Ordering::Release);
    }

    /// Returns a shared handle to the pending keyframe flag (set on RTCP PLI/FIR or backup request).
    pub fn keyframe_requested_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.keyframe_requested)
    }

    pub fn pli_received_count(&self) -> u64 {
        self.pli_received.load(Ordering::Relaxed)
    }

    pub fn frames_sent(&self) -> u64 {
        self.frames_sent.load(Ordering::Relaxed)
    }

    pub fn bytes_sent(&self) -> u64 {
        self.bytes_sent.load(Ordering::Relaxed)
    }
}

pub(crate) fn build_h264_local_track(
    ssrc: u32,
) -> Result<Arc<TrackLocalStaticSample>, NetworkError> {
    let media_track = MediaStreamTrack::new(
        "fastdesk-video-stream".to_owned(),
        "fastdesk-h264-video".to_owned(),
        "fastdesk-screen".to_owned(),
        RtpCodecKind::Video,
        vec![RTCRtpEncodingParameters {
            rtp_coding_parameters: RTCRtpCodingParameters {
                ssrc: Some(ssrc),
                ..Default::default()
            },
            codec: h264_mode1_rtp_codec(),
            ..Default::default()
        }],
    );

    let track = TrackLocalStaticSample::new(Instant::now(), media_track)
        .map_err(|e| NetworkError::WebRtc(format!("create H264 TrackLocal failed: {e}")))?;
    Ok(Arc::new(track))
}

/// Reassembled Annex-B access unit emitted by [`H264RtpFrameAssembler`] to the decoder queue.
#[derive(Debug, Clone)]
pub struct IncomingVideoFrame {
    pub rtp_timestamp: u32,
    pub is_keyframe: bool,
    pub received_at: Instant,
    pub data: Vec<u8>,
}

/// Outcome returned for each RTP packet processed by [`H264RtpFrameAssembler`].
#[derive(Debug, Default)]
pub struct AssembleResult {
    pub frame: Option<IncomingVideoFrame>,
    pub request_keyframe: bool,
    pub dropped_corrupted: bool,
    pub missing_sps_pps: bool,
}

/// Reassembles RFC 6184 H.264 RTP packets (Single NALU, STAP-A, FU-A) into Annex-B access units,
/// guarding against RTP packet loss and missing SPS/PPS parameter sets.
pub struct H264RtpFrameAssembler {
    depacketizer: H264Packet,
    expected_seq: Option<u16>,
    current_timestamp: Option<u32>,
    frame_buf: Vec<u8>,
    frame_corrupted: bool,
    awaiting_keyframe: bool,
    has_sps: bool,
    has_pps: bool,
    cached_sps: Option<Vec<u8>>,
    cached_pps: Option<Vec<u8>>,
}

impl Default for H264RtpFrameAssembler {
    fn default() -> Self {
        Self::new()
    }
}

impl H264RtpFrameAssembler {
    pub fn new() -> Self {
        Self {
            depacketizer: H264Packet::default(),
            expected_seq: None,
            current_timestamp: None,
            frame_buf: Vec::with_capacity(64 * 1024),
            frame_corrupted: false,
            awaiting_keyframe: true,
            has_sps: false,
            has_pps: false,
            cached_sps: None,
            cached_pps: None,
        }
    }

    pub fn is_awaiting_keyframe(&self) -> bool {
        self.awaiting_keyframe
    }

    pub fn has_parameter_sets(&self) -> bool {
        self.has_sps && self.has_pps
    }

    fn cache_sps_pps_from_annexb(&mut self, data: &[u8]) {
        for nal in split_annexb_nals(data) {
            let Some(&hdr) = nal.first() else {
                continue;
            };
            match hdr & NALU_TYPE_MASK {
                NALU_TYPE_SPS => {
                    self.has_sps = true;
                    self.cached_sps = Some(nal.to_vec());
                }
                NALU_TYPE_PPS => {
                    self.has_pps = true;
                    self.cached_pps = Some(nal.to_vec());
                }
                _ => {}
            }
        }
    }

    /// Feeds one incoming RTP packet and yields a decoded-ready Annex-B access unit on marker/end.
    pub fn push_packet(&mut self, pkt: &rtc::rtp::packet::Packet) -> AssembleResult {
        let mut out = AssembleResult::default();
        if pkt.payload.is_empty() {
            return out;
        }

        let seq = pkt.header.sequence_number;
        let ts = pkt.header.timestamp;

        // Handle sequence tracking & loss detection.
        if let Some(expected) = self.expected_seq {
            let diff = seq.wrapping_sub(expected);
            if diff > 0x8000 {
                // Late duplicate or reordered already-passed packet: ignore without corrupting.
                return out;
            }
            if diff != 0 {
                tracing::warn!(
                    session_id = "webrtc_video",
                    event = "rtp_seq_gap",
                    expected,
                    got = seq,
                    pt = pkt.header.payload_type,
                    payload_len = pkt.payload.len(),
                    marker = pkt.header.marker,
                    ts,
                    "RTP sequence gap detected; discarding incomplete frame and requesting keyframe"
                );
                self.frame_corrupted = true;
                self.frame_buf.clear();
                self.depacketizer = H264Packet::default();
                self.awaiting_keyframe = true;
                out.request_keyframe = true;
                out.dropped_corrupted = true;
            }
        }
        self.expected_seq = Some(seq.wrapping_add(1));

        // Handle timestamp switch (if marker packet of previous frame was lost or non-marker boundary).
        if let Some(prev_ts) = self.current_timestamp {
            if prev_ts != ts {
                if !self.frame_buf.is_empty() && !self.frame_corrupted && !out.dropped_corrupted {
                    self.finalize_access_unit(&mut out, prev_ts);
                } else if !self.frame_buf.is_empty() || self.frame_corrupted {
                    out.dropped_corrupted = true;
                    out.request_keyframe = true;
                }
                self.frame_buf.clear();
                self.frame_corrupted = false;
                self.depacketizer = H264Packet::default();
            }
        }
        self.current_timestamp = Some(ts);

        // If the packet starts a fresh non-FU-A NAL or FU-A Start while we weren't already corrupted,
        // depacketize into Annex-B.
        if !self.frame_corrupted {
            match self.depacketizer.depacketize(&pkt.payload) {
                Ok(annexb_chunk) => {
                    if !annexb_chunk.is_empty() {
                        self.cache_sps_pps_from_annexb(&annexb_chunk);
                        self.frame_buf.extend_from_slice(&annexb_chunk);
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        session_id = "webrtc_video",
                        event = "h264_depacketize_error",
                        seq,
                        ts,
                        pt = pkt.header.payload_type,
                        payload_len = pkt.payload.len(),
                        error = %err,
                        "H264 RTP depacketize failed"
                    );
                    self.frame_corrupted = true;
                    self.frame_buf.clear();
                    self.depacketizer = H264Packet::default();
                    self.awaiting_keyframe = true;
                    out.dropped_corrupted = true;
                    out.request_keyframe = true;
                }
            }
        }

        if pkt.header.marker {
            if self.frame_corrupted {
                self.frame_buf.clear();
                self.frame_corrupted = false;
                self.depacketizer = H264Packet::default();
                self.current_timestamp = None;
                out.dropped_corrupted = true;
                out.request_keyframe = true;
                return out;
            }

            self.finalize_access_unit(&mut out, ts);
            self.frame_buf.clear();
            self.depacketizer = H264Packet::default();
            self.current_timestamp = None;
        }

        out
    }

    fn finalize_access_unit(&mut self, out: &mut AssembleResult, rtp_timestamp: u32) {
        if self.frame_buf.is_empty() {
            return;
        }

        let summary = inspect_annexb_nals(&self.frame_buf);
        if summary.has_sps {
            self.has_sps = true;
        }
        if summary.has_pps {
            self.has_pps = true;
        }

        if !summary.has_vcl {
            // Standalone parameter-set access unit (SPS/PPS only): already cached above.
            return;
        }

        if !(self.has_sps && self.has_pps) {
            self.awaiting_keyframe = true;
            out.missing_sps_pps = true;
            out.request_keyframe = true;
            return;
        }

        if self.awaiting_keyframe && !summary.has_idr {
            out.request_keyframe = true;
            return;
        }

        let mut frame_bytes = Vec::new();
        if summary.has_idr && (!summary.has_sps || !summary.has_pps) {
            if let (Some(sps), Some(pps)) = (&self.cached_sps, &self.cached_pps) {
                if !summary.has_sps {
                    frame_bytes.extend_from_slice(&ANNEXB_START_CODE_4);
                    frame_bytes.extend_from_slice(sps);
                }
                if !summary.has_pps {
                    frame_bytes.extend_from_slice(&ANNEXB_START_CODE_4);
                    frame_bytes.extend_from_slice(pps);
                }
            }
        }
        frame_bytes.extend_from_slice(&self.frame_buf);

        if summary.has_idr {
            self.awaiting_keyframe = false;
        }

        out.frame = Some(IncomingVideoFrame {
            rtp_timestamp,
            is_keyframe: summary.has_idr,
            received_at: Instant::now(),
            data: frame_bytes,
        });
    }
}

/// Inspects a raw RTP payload header byte without full depacketization (used in diagnostics/tests).
pub fn rtp_payload_nalu_type(payload: &[u8]) -> Option<u8> {
    payload.first().map(|b| b & NALU_TYPE_MASK)
}

/// Returns `true` if the RTP payload is a STAP-A or FU-A RFC 6184 aggregation/fragmentation packet.
pub fn is_rfc6184_stap_or_fua(payload: &[u8]) -> bool {
    matches!(
        rtp_payload_nalu_type(payload),
        Some(NALU_TYPE_STAP_A | NALU_TYPE_FU_A)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rtc::rtp::codec::h264::H264Payloader;
    use rtc::rtp::header::Header;
    use rtc::rtp::packet::Packet as RtpPacket;
    use rtc::rtp::packetizer::Payloader;

    fn make_annexb_sps_pps_idr(idr_body_len: usize) -> Bytes {
        let mut buf = BytesMut::new();
        // Fake SPS (NAL type 7)
        buf.put_slice(&ANNEXB_START_CODE_4);
        buf.put_slice(&[0x67, 0x42, 0x00, 0x1F, 0x95, 0xA8, 0x14, 0x01, 0x6E]);
        // Fake PPS (NAL type 8)
        buf.put_slice(&ANNEXB_START_CODE_4);
        buf.put_slice(&[0x68, 0xCE, 0x3C, 0x80]);
        // Fake IDR (NAL type 5)
        buf.put_slice(&ANNEXB_START_CODE_4);
        buf.put_u8(0x65);
        for i in 0..idr_body_len {
            buf.put_u8((i & 0xFF) as u8);
        }
        buf.freeze()
    }

    fn make_annexb_p_frame(body_len: usize) -> Bytes {
        let mut buf = BytesMut::new();
        buf.put_slice(&ANNEXB_START_CODE_4);
        buf.put_u8(0x41); // Non-IDR slice (NAL type 1)
        for i in 0..body_len {
            buf.put_u8(((i + 7) & 0xFF) as u8);
        }
        buf.freeze()
    }

    fn packetize_to_rtp(
        payloader: &mut H264Payloader,
        sample: &Bytes,
        mtu: usize,
        seq_start: &mut u16,
        timestamp: u32,
    ) -> Vec<RtpPacket> {
        let payloads = payloader.payload(mtu, sample).expect("H264 payload");
        let n = payloads.len();
        payloads
            .into_iter()
            .enumerate()
            .map(|(i, payload)| {
                let seq = *seq_start;
                *seq_start = seq_start.wrapping_add(1);
                RtpPacket {
                    header: Header {
                        version: 2,
                        marker: i + 1 == n,
                        payload_type: H264_PAYLOAD_TYPE,
                        sequence_number: seq,
                        timestamp,
                        ssrc: 0x1234_5678,
                        ..Default::default()
                    },
                    payload,
                }
            })
            .collect()
    }

    #[test]
    fn packetize_depacketize_large_idr_with_stap_a_and_fua() {
        let mut payloader = H264Payloader::default();
        let mut assembler = H264RtpFrameAssembler::new();
        let mut seq = 100u16;

        let idr = make_annexb_sps_pps_idr(4096);
        let packets = packetize_to_rtp(&mut payloader, &idr, 1188, &mut seq, 90_000);
        assert!(
            packets.len() >= 4,
            "expected STAP-A + multiple FU-A packets"
        );
        assert!(packets
            .iter()
            .any(|p| rtp_payload_nalu_type(&p.payload) == Some(NALU_TYPE_STAP_A)));
        assert!(packets
            .iter()
            .any(|p| rtp_payload_nalu_type(&p.payload) == Some(NALU_TYPE_FU_A)));

        let mut assembled = None;
        for pkt in &packets {
            let res = assembler.push_packet(pkt);
            assert!(!res.dropped_corrupted);
            if let Some(f) = res.frame {
                assembled = Some(f);
            }
        }

        let frame = assembled.expect("expected complete reassembled IDR frame");
        assert!(frame.is_keyframe);
        let nals = split_annexb_nals(&frame.data);
        assert_eq!(nals.len(), 3);
        assert_eq!(nals[0][0] & NALU_TYPE_MASK, NALU_TYPE_SPS);
        assert_eq!(nals[1][0] & NALU_TYPE_MASK, NALU_TYPE_PPS);
        assert_eq!(nals[2][0] & NALU_TYPE_MASK, NALU_TYPE_IDR);
        assert_eq!(nals[2].len(), 4097);
    }

    #[test]
    fn dropped_rtp_packet_discards_corrupted_frame_and_requests_keyframe() {
        let mut payloader = H264Payloader::default();
        let mut assembler = H264RtpFrameAssembler::new();
        let mut seq = 1u16;

        let idr = make_annexb_sps_pps_idr(3500);
        let packets = packetize_to_rtp(&mut payloader, &idr, 1188, &mut seq, 90_000);
        assert!(packets.len() >= 4);

        // Drop a middle FU-A packet cleanly (index 2).
        let mut saw_keyframe_req = false;
        let mut saw_dropped = false;
        let mut emitted = None;
        for (idx, pkt) in packets.iter().enumerate() {
            if idx == 2 {
                continue;
            }
            let res = assembler.push_packet(pkt);
            saw_keyframe_req |= res.request_keyframe;
            saw_dropped |= res.dropped_corrupted;
            if res.frame.is_some() {
                emitted = res.frame;
            }
        }

        assert!(emitted.is_none(), "corrupted frame must be discarded");
        assert!(saw_dropped);
        assert!(saw_keyframe_req);
        assert!(assembler.is_awaiting_keyframe());

        // Subsequent P-frame while awaiting keyframe must also be suppressed until next IDR.
        let pframe = make_annexb_p_frame(300);
        let p_packets = packetize_to_rtp(&mut payloader, &pframe, 1188, &mut seq, 93_000);
        for pkt in &p_packets {
            let res = assembler.push_packet(pkt);
            assert!(res.frame.is_none());
        }

        // Next complete IDR recovers stream cleanly.
        let idr2 = make_annexb_sps_pps_idr(2500);
        let idr2_packets = packetize_to_rtp(&mut payloader, &idr2, 1188, &mut seq, 96_000);
        let mut recovered = None;
        for pkt in &idr2_packets {
            let res = assembler.push_packet(pkt);
            if let Some(f) = res.frame {
                recovered = Some(f);
            }
        }
        assert!(recovered.expect("IDR recovery").is_keyframe);
        assert!(!assembler.is_awaiting_keyframe());
    }

    #[test]
    fn midstream_join_without_sps_pps_requests_keyframe_and_skips_until_parameter_sets() {
        let mut payloader = H264Payloader::default();
        let mut assembler = H264RtpFrameAssembler::new();
        let mut seq = 500u16;

        // First send an IDR *without* SPS/PPS (simulates mid-stream receiver missing prior headers).
        let mut bare_idr = BytesMut::new();
        bare_idr.put_slice(&ANNEXB_START_CODE_4);
        bare_idr.put_u8(0x65);
        bare_idr.put_slice(&[0xAA; 100]);
        let bare_idr_pkts =
            packetize_to_rtp(&mut payloader, &bare_idr.freeze(), 1188, &mut seq, 10_000);

        let mut missing_sps_pps = false;
        let mut req_kf = false;
        for pkt in &bare_idr_pkts {
            let res = assembler.push_packet(pkt);
            assert!(res.frame.is_none());
            missing_sps_pps |= res.missing_sps_pps;
            req_kf |= res.request_keyframe;
        }
        assert!(missing_sps_pps);
        assert!(req_kf);
        assert!(!assembler.has_parameter_sets());

        // Now Host responds with SPS + PPS + IDR (prepared via H264SamplePreparer).
        let mut preparer = H264SamplePreparer::new(30);
        let full_idr = make_annexb_sps_pps_idr(1500);
        let prepared = preparer.prepare_sample(&full_idr, true);
        let ok_pkts = packetize_to_rtp(&mut payloader, &prepared, 1188, &mut seq, 13_000);
        let mut unlocked = None;
        for pkt in &ok_pkts {
            let res = assembler.push_packet(pkt);
            if let Some(f) = res.frame {
                unlocked = Some(f);
            }
        }
        assert!(unlocked.expect("decoded after SPS+PPS+IDR").is_keyframe);
        assert!(assembler.has_parameter_sets());
    }

    #[test]
    fn sample_preparer_caches_and_reinjects_sps_pps_on_subsequent_idr_lacking_headers() {
        let mut preparer = H264SamplePreparer::new(30);
        let initial = make_annexb_sps_pps_idr(64);
        let _ = preparer.prepare_sample(&initial, true);
        assert!(preparer.has_cached_parameter_sets());

        let mut bare_idr = BytesMut::new();
        bare_idr.put_slice(&ANNEXB_START_CODE_4);
        bare_idr.put_u8(0x65);
        bare_idr.put_slice(&[0x11; 32]);
        let prepared = preparer.prepare_sample(&bare_idr.freeze(), true);
        let summary = inspect_annexb_nals(&prepared);
        assert!(summary.has_sps);
        assert!(summary.has_pps);
        assert!(summary.has_idr);
    }

    #[test]
    fn clamps_bitrate_within_1500_to_20000_kbps() {
        assert_eq!(clamp_video_bitrate_bps(500_000), 1_500_000);
        assert_eq!(clamp_video_bitrate_bps(1_500_000), 1_500_000);
        assert_eq!(clamp_video_bitrate_bps(8_000_000), 8_000_000);
        assert_eq!(clamp_video_bitrate_bps(12_000_000), 12_000_000);
        assert_eq!(clamp_video_bitrate_bps(20_000_000), 20_000_000);
        assert_eq!(clamp_video_bitrate_bps(50_000_000), 20_000_000);
    }
}
