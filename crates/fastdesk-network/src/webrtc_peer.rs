use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::BytesMut;
use fastdesk_core::{
    flush_ice_noise_warnings, reset_ice_noise_counters, DeviceIdentity, IceTransportPolicy,
    LatestQueue, LocalRuntimeConfig,
};
use fastdesk_input::{
    classify_wire_message_channel, is_file_transfer_message, InputChannelKind, MouseButtonGuard,
    MouseMoveCoalescer, UnreliableLossTracker, INPUT_HEARTBEAT_INTERVAL, MOUSE_COALESCE_INTERVAL,
};
use fastdesk_protocol::{
    decode_message, encode_message, ButtonState, InputEvent, MouseButton, SignalingMessage,
    WireMessage,
};
use parking_lot::Mutex;
use rtc::interceptor::Slot;
use rtc::peer_connection::configuration::media_engine::MIME_TYPE_RTX;
use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtc::rtp_transceiver::rtp_sender::{RTCRtpCodec, RTCRtpCodecParameters, RtpCodecKind};
use rtc::statistics::report::RTCStatsReportEntry;
use rtc::statistics::stats::ice_candidate_pair::RTCStatsIceCandidatePairState;
use rtc::statistics::StatsSelector;
use tokio::sync::{mpsc, Notify};
use webrtc::data_channel::{DataChannel, DataChannelEvent, RTCDataChannelInit};
use webrtc::media_stream::track_local::TrackLocal;
use webrtc::media_stream::track_remote::{TrackRemote, TrackRemoteEvent};
use webrtc::peer_connection::{
    register_default_interceptors, MediaEngine, PeerConnection, PeerConnectionBuilder,
    PeerConnectionEventHandler, RTCConfiguration, RTCConfigurationBuilder, RTCIceCandidateInit,
    RTCIceGatheringState, RTCIceServer, RTCIceTransportPolicy, RTCPeerConnectionIceEvent,
    RTCPeerConnectionState, RTCSessionDescription, Registry, SettingEngineBuilder,
};
use webrtc::runtime::{default_runtime, Runtime};

use crate::ice_info::{
    classify_candidate_pair, enumerate_network_interfaces, format_diagnostic_ip,
    lookup_interface_for_ip, IceCandidateKind, IceRouteInfo, NetworkInterfaceInfo,
};
use crate::webrtc_video::{
    build_h264_local_track, h264_mode1_codec_parameters, H264RtpFrameAssembler, H264VideoSender,
    IncomingVideoFrame, RtcpKeyframeForwarderBuilder, H264_CLOCK_RATE, H264_PAYLOAD_TYPE,
    H264_RTX_PAYLOAD_TYPE,
};
use crate::{NetworkError, SessionTransport, SignalingClient, TransportStats};

pub const DC_INPUT_UNRELIABLE: &str = "input-unreliable";
pub const DC_INPUT_RELIABLE: &str = "input-reliable";
pub const DC_FILE_TRANSFER: &str = "file-transfer";

/// Snapshot of packet counts, 16 ms mouse coalescing, and heartbeat loss across input DataChannels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InputChannelStats {
    pub unreliable_tx_packets: u64,
    pub unreliable_rx_packets: u64,
    pub unreliable_coalesced_moves: u64,
    pub unreliable_heartbeat_tx: u64,
    pub unreliable_heartbeat_rx: u64,
    pub unreliable_heartbeat_lost: u64,
    pub unreliable_tx_dropped_not_ready: u64,
    pub reliable_tx_packets: u64,
    pub reliable_rx_packets: u64,
    pub auto_released_buttons: u64,
}

#[derive(Default)]
struct InputChannelState {
    unreliable_tx_packets: AtomicU64,
    unreliable_rx_packets: AtomicU64,
    unreliable_coalesced_moves: AtomicU64,
    unreliable_heartbeat_tx: AtomicU64,
    unreliable_heartbeat_rx: AtomicU64,
    unreliable_heartbeat_lost: AtomicU64,
    unreliable_tx_dropped_not_ready: AtomicU64,
    reliable_tx_packets: AtomicU64,
    reliable_rx_packets: AtomicU64,
    auto_released_buttons: AtomicU64,
    coalescer: Mutex<MouseMoveCoalescer>,
    loss_tracker: Mutex<UnreliableLossTracker>,
    button_guard: Mutex<MouseButtonGuard>,
    hb_seq: AtomicU32,
    unreliable_pump_running: AtomicBool,
    reliable_watchdog_running: AtomicBool,
    pause_input_heartbeat: AtomicBool,
}

impl InputChannelState {
    fn snapshot(&self) -> InputChannelStats {
        InputChannelStats {
            unreliable_tx_packets: self.unreliable_tx_packets.load(Ordering::Relaxed),
            unreliable_rx_packets: self.unreliable_rx_packets.load(Ordering::Relaxed),
            unreliable_coalesced_moves: self.unreliable_coalesced_moves.load(Ordering::Relaxed),
            unreliable_heartbeat_tx: self.unreliable_heartbeat_tx.load(Ordering::Relaxed),
            unreliable_heartbeat_rx: self.unreliable_heartbeat_rx.load(Ordering::Relaxed),
            unreliable_heartbeat_lost: self.unreliable_heartbeat_lost.load(Ordering::Relaxed),
            unreliable_tx_dropped_not_ready: self
                .unreliable_tx_dropped_not_ready
                .load(Ordering::Relaxed),
            reliable_tx_packets: self.reliable_tx_packets.load(Ordering::Relaxed),
            reliable_rx_packets: self.reliable_rx_packets.load(Ordering::Relaxed),
            auto_released_buttons: self.auto_released_buttons.load(Ordering::Relaxed),
        }
    }
}

fn extract_mouse_button(msg: &WireMessage) -> Option<(MouseButton, ButtonState)> {
    match msg {
        WireMessage::Input(InputEvent::MouseButton { button, state })
        | WireMessage::ReliableInput {
            event: InputEvent::MouseButton { button, state },
            ..
        } => Some((*button, *state)),
        _ => None,
    }
}

fn wire_message_kind_label(msg: &WireMessage) -> &'static str {
    match msg {
        WireMessage::Input(InputEvent::MouseMove { .. }) => "MouseMove",
        WireMessage::Input(InputEvent::MouseWheel { .. }) => "MouseWheel",
        WireMessage::Input(InputEvent::MouseButton { .. }) => "MouseButton",
        WireMessage::Input(InputEvent::KeyEvent { .. }) => "KeyEvent",
        WireMessage::Input(InputEvent::GamepadAnalog { .. }) => "GamepadAnalog",
        WireMessage::Input(InputEvent::GamepadButton { .. }) => "GamepadButton",
        WireMessage::Input(InputEvent::GamepadConnected { .. }) => "GamepadConnected",
        WireMessage::ReliableInput {
            event: InputEvent::MouseButton { .. },
            ..
        } => "ReliableMouseButton",
        WireMessage::ReliableInput {
            event: InputEvent::KeyEvent { .. },
            ..
        } => "ReliableKeyEvent",
        WireMessage::ReliableInput {
            event: InputEvent::GamepadButton { .. },
            ..
        } => "ReliableGamepadButton",
        WireMessage::ReliableInput {
            event: InputEvent::GamepadConnected { .. },
            ..
        } => "ReliableGamepadConnected",
        WireMessage::ReliableInput { .. } => "ReliableInput",
        WireMessage::InputHeartbeat { .. } => "InputHeartbeat",
        WireMessage::InputAck { .. } => "InputAck",
        WireMessage::Ping { .. } => "Ping",
        WireMessage::Pong { .. } => "Pong",
        WireMessage::RequestKeyframe => "RequestKeyframe",
        WireMessage::SetBitrate { .. } => "SetBitrate",
        WireMessage::SetVideoMode { .. } => "SetVideoMode",
        WireMessage::SetAudioEnabled { .. } => "SetAudioEnabled",
        WireMessage::AudioFrame { .. } => "AudioFrame",
        WireMessage::TrustGrant { .. } => "TrustGrant",
        WireMessage::HostNetworkInfo { .. } => "HostNetworkInfo",
        WireMessage::FileOffer { .. } => "FileOffer",
        WireMessage::FileAccept { .. } => "FileAccept",
        WireMessage::FileChunk { .. } => "FileChunk",
        WireMessage::FileAck { .. } => "FileAck",
        WireMessage::FileComplete { .. } => "FileComplete",
        WireMessage::FileCancel { .. } => "FileCancel",
        WireMessage::HostDesktopState { .. } => "HostDesktopState",
        WireMessage::Disconnect => "Disconnect",
        WireMessage::Hello { .. } => "Hello",
        WireMessage::HelloAck { .. } => "HelloAck",
    }
}

fn log_input_channel_stats(reason: &str, stats: InputChannelStats) {
    tracing::info!(
        session_id = "input",
        event = "input_channel_stats",
        reason,
        unreliable_tx = stats.unreliable_tx_packets,
        unreliable_rx = stats.unreliable_rx_packets,
        coalesced_moves = stats.unreliable_coalesced_moves,
        hb_tx = stats.unreliable_heartbeat_tx,
        hb_rx = stats.unreliable_heartbeat_rx,
        hb_lost = stats.unreliable_heartbeat_lost,
        unreliable_dropped_not_ready = stats.unreliable_tx_dropped_not_ready,
        reliable_tx = stats.reliable_tx_packets,
        reliable_rx = stats.reliable_rx_packets,
        auto_released_buttons = stats.auto_released_buttons,
        "Input DataChannel packet and coalescing summary"
    );
}

/// Extracts normalized `a=fingerprint:...` lines from an SDP string for Ed25519 anti-MITM signing.
pub fn extract_sdp_fingerprints(sdp: &str) -> String {
    let mut fps: Vec<&str> = sdp
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("a=fingerprint:"))
        .collect();
    fps.sort_unstable();
    fps.join("\n")
}

/// Signs the local SDP DTLS fingerprints using the device's Ed25519 private key.
pub fn sign_sdp_fingerprints(identity: &DeviceIdentity, sdp: &str) -> Result<String, NetworkError> {
    let fp = extract_sdp_fingerprints(sdp);
    if fp.is_empty() {
        return Err(NetworkError::Auth(
            "local SDP missing DTLS fingerprint".into(),
        ));
    }
    let sig = identity.sign(fp.as_bytes());
    Ok(hex::encode(sig))
}

/// Verifies a remote peer's Ed25519 signature over the DTLS fingerprints in its SDP.
pub fn verify_sdp_fingerprints(
    peer_pubkey_hex: &str,
    sdp: &str,
    sig_hex: &str,
) -> Result<(), NetworkError> {
    let fp = extract_sdp_fingerprints(sdp);
    if fp.is_empty() {
        return Err(NetworkError::Auth(
            "remote SDP missing DTLS fingerprint".into(),
        ));
    }
    let raw_sig = hex::decode(sig_hex)
        .map_err(|e| NetworkError::Auth(format!("invalid DTLS signature hex: {e}")))?;
    let sig_arr: [u8; 64] = raw_sig
        .try_into()
        .map_err(|_| NetworkError::Auth("invalid DTLS signature length".into()))?;
    DeviceIdentity::verify_hex(peer_pubkey_hex, fp.as_bytes(), &sig_arr)
        .map_err(|e| NetworkError::Auth(format!("DTLS fingerprint signature mismatch: {e}")))
}

/// Builds `RTCConfiguration` from `LocalRuntimeConfig` without logging any TURN secrets.
pub fn build_rtc_configuration(cfg: &LocalRuntimeConfig, force_relay: bool) -> RTCConfiguration {
    let mut ice_servers = Vec::new();
    if !cfg.stun_urls.is_empty() {
        ice_servers.push(RTCIceServer {
            urls: cfg.stun_urls.clone(),
            ..Default::default()
        });
    }
    if !cfg.turn.urls.is_empty() {
        ice_servers.push(RTCIceServer {
            urls: cfg.turn.urls.clone(),
            username: cfg.turn.username.clone(),
            credential: cfg.turn.credential.as_str().to_string(),
        });
    }

    let policy = if force_relay || cfg.ice_transport_policy == IceTransportPolicy::Relay {
        RTCIceTransportPolicy::Relay
    } else {
        RTCIceTransportPolicy::All
    };

    RTCConfigurationBuilder::new()
        .with_ice_servers(ice_servers)
        .with_ice_transport_policy(policy)
        .build()
}

struct PeerEvents {
    runtime: Arc<dyn Runtime>,
    local_interfaces: Arc<Vec<NetworkInterfaceInfo>>,
    ice_tx: mpsc::UnboundedSender<RTCIceCandidateInit>,
    state_tx: mpsc::UnboundedSender<RTCPeerConnectionState>,
    gather_tx: mpsc::UnboundedSender<RTCIceGatheringState>,
    dc_unreliable: Arc<Mutex<Option<Arc<dyn DataChannel>>>>,
    dc_reliable: Arc<Mutex<Option<Arc<dyn DataChannel>>>>,
    dc_file: Arc<Mutex<Option<Arc<dyn DataChannel>>>>,
    input_state: Arc<InputChannelState>,
    incoming_tx: mpsc::Sender<WireMessage>,
    remote_video_track: Arc<Mutex<Option<Arc<dyn TrackRemote>>>>,
    video_queue: Arc<LatestQueue<IncomingVideoFrame>>,
    video_notify: Arc<Notify>,
    video_dropped_frames: Arc<AtomicU64>,
    video_rx_frames: Arc<AtomicU64>,
    pli_sent_count: Arc<AtomicU64>,
}

fn spawn_unreliable_pump(
    runtime: Arc<dyn Runtime>,
    slot: Arc<Mutex<Option<Arc<dyn DataChannel>>>>,
    input_state: Arc<InputChannelState>,
) {
    if input_state
        .unreliable_pump_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }

    runtime.clone().spawn(Box::pin(async move {
        let mut tick = runtime.interval(MOUSE_COALESCE_INTERVAL);
        let mut last_hb = runtime.now();

        loop {
            tick.tick().await;
            let Some(dc) = slot.lock().clone() else {
                break;
            };
            let now = runtime.now();

            let pending_move = {
                let mut coalescer = input_state.coalescer.lock();
                let pos = coalescer.pop_ready(now);
                input_state
                    .unreliable_coalesced_moves
                    .store(coalescer.coalesced_count(), Ordering::Relaxed);
                pos
            };
            if let Some((x_norm, y_norm)) = pending_move {
                let msg = WireMessage::Input(InputEvent::MouseMove { x_norm, y_norm });
                if let Ok(payload) = encode_message(&msg) {
                    if dc.send(BytesMut::from(payload.as_slice())).await.is_ok() {
                        let tx = input_state
                            .unreliable_tx_packets
                            .fetch_add(1, Ordering::Relaxed)
                            + 1;
                        tracing::debug!(
                            session_id = "input",
                            event = "input_packet_tx",
                            channel = DC_INPUT_UNRELIABLE,
                            kind = "MouseMoveCoalesced",
                            tx_total = tx,
                            "Flushed 16ms coalesced MouseMove over unreliable DataChannel"
                        );
                    }
                }
            }

            if !input_state.pause_input_heartbeat.load(Ordering::Relaxed)
                && now.saturating_duration_since(last_hb) >= INPUT_HEARTBEAT_INTERVAL
            {
                last_hb = now;
                let seq = input_state.hb_seq.fetch_add(1, Ordering::Relaxed);
                let hb = WireMessage::InputHeartbeat { seq };
                if let Ok(payload) = encode_message(&hb) {
                    if dc.send(BytesMut::from(payload.as_slice())).await.is_ok() {
                        let tx = input_state
                            .unreliable_tx_packets
                            .fetch_add(1, Ordering::Relaxed)
                            + 1;
                        let hb_tx = input_state
                            .unreliable_heartbeat_tx
                            .fetch_add(1, Ordering::Relaxed)
                            + 1;
                        tracing::debug!(
                            session_id = "input",
                            event = "input_packet_tx",
                            channel = DC_INPUT_UNRELIABLE,
                            kind = "InputHeartbeat",
                            seq,
                            hb_tx,
                            tx_total = tx,
                            "Sent 100ms input keepalive over unreliable DataChannel"
                        );
                    }
                }
            }
        }

        input_state
            .unreliable_pump_running
            .store(false, Ordering::Release);
    }));
}

fn spawn_reliable_button_watchdog(
    runtime: Arc<dyn Runtime>,
    slot: Arc<Mutex<Option<Arc<dyn DataChannel>>>>,
    input_state: Arc<InputChannelState>,
    incoming_tx: mpsc::Sender<WireMessage>,
) {
    if input_state
        .reliable_watchdog_running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }

    runtime.clone().spawn(Box::pin(async move {
        let mut tick = runtime.interval(Duration::from_millis(50));

        loop {
            tick.tick().await;
            if slot.lock().is_none() {
                break;
            }
            let now = runtime.now();
            let expired = {
                let mut guard = input_state.button_guard.lock();
                guard.release_expired(now)
            };
            for (button, silent_ms) in expired {
                input_state
                    .auto_released_buttons
                    .fetch_add(1, Ordering::Relaxed);
                tracing::warn!(
                    session_id = "input",
                    event = "mouse_button_auto_release",
                    button = ?button,
                    timeout_ms = 2000,
                    silent_ms,
                    "Safety net: auto-released mouse button after 2000 ms of complete input silence"
                );
                let _ = incoming_tx
                    .send(WireMessage::Input(InputEvent::MouseButton {
                        button,
                        state: ButtonState::Released,
                    }))
                    .await;
            }
        }

        input_state
            .reliable_watchdog_running
            .store(false, Ordering::Release);
    }));
}

fn spawn_dc_poll_loop(
    runtime: Arc<dyn Runtime>,
    dc: Arc<dyn DataChannel>,
    slot: Arc<Mutex<Option<Arc<dyn DataChannel>>>>,
    input_state: Arc<InputChannelState>,
    incoming_tx: mpsc::Sender<WireMessage>,
) {
    let rt_pump = Arc::clone(&runtime);
    runtime.spawn(Box::pin(async move {
        let label = dc.label().await.unwrap_or_default();
        while let Some(ev) = dc.poll().await {
            match ev {
                DataChannelEvent::OnOpen => {
                    *slot.lock() = Some(Arc::clone(&dc));
                    if label == DC_INPUT_UNRELIABLE {
                        tracing::info!(
                            session_id = "input",
                            event = "input_channel_ready",
                            channel = DC_INPUT_UNRELIABLE,
                            policy = "unordered,max_retransmits=0",
                            events = "MouseMove,MouseWheel,InputHeartbeat",
                            coalesce_ms = 16,
                            heartbeat_ms = 100,
                            "WebRTC unreliable input DataChannel open"
                        );
                        spawn_unreliable_pump(
                            Arc::clone(&rt_pump),
                            Arc::clone(&slot),
                            Arc::clone(&input_state),
                        );
                    } else if label == DC_INPUT_RELIABLE {
                        tracing::info!(
                            session_id = "input",
                            event = "input_channel_ready",
                            channel = DC_INPUT_RELIABLE,
                            policy = "ordered,reliable",
                            events = "MouseButton,KeyEvent,GamepadButton,Control",
                            button_silence_timeout_ms = 2000,
                            "WebRTC reliable input DataChannel open"
                        );
                        spawn_reliable_button_watchdog(
                            Arc::clone(&rt_pump),
                            Arc::clone(&slot),
                            Arc::clone(&input_state),
                            incoming_tx.clone(),
                        );
                    } else {
                        tracing::info!(
                            session_id = "file",
                            event = "file_channel_ready",
                            channel = DC_FILE_TRANSFER,
                            policy = "ordered,reliable",
                            "WebRTC file-transfer DataChannel open"
                        );
                    }
                }
                DataChannelEvent::OnMessage(msg) => {
                    if let Ok(wire) = decode_message(&msg.data) {
                        let now = rt_pump.now();
                        if let Some((button, state)) = extract_mouse_button(&wire) {
                            let held = {
                                let mut guard = input_state.button_guard.lock();
                                guard.on_button(button, state, now);
                                guard.held_buttons()
                            };
                            tracing::debug!(
                                session_id = "input",
                                event = "mouse_button_rx",
                                channel = %label,
                                button = ?button,
                                state = ?state,
                                held_buttons = ?held,
                                "Processed incoming MouseButton event"
                            );
                        } else {
                            // Refresh silence watchdog on any live activity (InputHeartbeat, MouseMove, Wheel, Key, Ping).
                            input_state.button_guard.lock().touch_activity(now);
                        }

                        if label == DC_INPUT_UNRELIABLE {
                            let rx_total = input_state
                                .unreliable_rx_packets
                                .fetch_add(1, Ordering::Relaxed)
                                + 1;
                            if let WireMessage::InputHeartbeat { seq } = wire {
                                let (hb_rx, estimated_lost) =
                                    input_state.loss_tracker.lock().record_seq(seq);
                                input_state
                                    .unreliable_heartbeat_rx
                                    .store(hb_rx, Ordering::Relaxed);
                                input_state
                                    .unreliable_heartbeat_lost
                                    .store(estimated_lost, Ordering::Relaxed);
                                tracing::debug!(
                                    session_id = "input",
                                    event = "input_packet_rx",
                                    channel = DC_INPUT_UNRELIABLE,
                                    kind = "InputHeartbeat",
                                    seq,
                                    hb_rx,
                                    estimated_lost,
                                    rx_total,
                                    "Received unreliable input heartbeat"
                                );
                                continue;
                            }
                            tracing::debug!(
                                session_id = "input",
                                event = "input_packet_rx",
                                channel = DC_INPUT_UNRELIABLE,
                                kind = wire_message_kind_label(&wire),
                                rx_total,
                                "Received unreliable input event"
                            );
                            let _ = incoming_tx.try_send(wire);
                        } else {
                            let rx_total = input_state
                                .reliable_rx_packets
                                .fetch_add(1, Ordering::Relaxed)
                                + 1;
                            tracing::debug!(
                                session_id = "input",
                                event = "input_packet_rx",
                                channel = DC_INPUT_RELIABLE,
                                kind = wire_message_kind_label(&wire),
                                rx_total,
                                "Received reliable input/control event"
                            );
                            // Never drop reliable events (clicks/keys/MouseButton::Up) under queue pressure.
                            let _ = incoming_tx.send(wire).await;
                        }
                    }
                }
                DataChannelEvent::OnClose => {
                    tracing::info!(
                        session_id = "webrtc",
                        event = "datachannel_close",
                        label = %label,
                        "WebRTC DataChannel closed"
                    );
                    *slot.lock() = None;
                    if label == DC_INPUT_UNRELIABLE {
                        input_state
                            .unreliable_pump_running
                            .store(false, Ordering::Release);
                    } else if label == DC_INPUT_RELIABLE {
                        input_state
                            .reliable_watchdog_running
                            .store(false, Ordering::Release);
                        let orphaned = input_state.button_guard.lock().clear_all();
                        for button in orphaned {
                            let _ = incoming_tx
                                .send(WireMessage::Input(InputEvent::MouseButton {
                                    button,
                                    state: ButtonState::Released,
                                }))
                                .await;
                        }
                    }
                    log_input_channel_stats("datachannel_close", input_state.snapshot());
                    break;
                }
                _ => {}
            }
        }
    }));
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for PeerEvents {
    async fn on_ice_candidate(&self, event: RTCPeerConnectionIceEvent) {
        let cand = &event.candidate;
        let kind = IceCandidateKind::from_webrtc_type(cand.typ);
        let (addr_fmt, scope) = format_diagnostic_ip(&cand.address);
        let iface_lookup_ip = if kind == IceCandidateKind::Host {
            cand.address.as_str()
        } else if !cand.related_address.is_empty() {
            cand.related_address.as_str()
        } else {
            cand.address.as_str()
        };
        let iface = lookup_interface_for_ip(&self.local_interfaces, iface_lookup_ip);
        let ip_family = if cand.address.contains(':') {
            "udp6"
        } else {
            "udp4"
        };
        tracing::info!(
            session_id = "ice_diag",
            event = "ice_candidate_gathered",
            kind = kind.label(),
            ip_family,
            scope,
            addr = %addr_fmt,
            port = cand.port,
            protocol = %cand.protocol,
            interface = %iface,
            "Gathered local ICE candidate"
        );
        if let Ok(init) = cand.to_json() {
            let _ = self.ice_tx.send(init);
        }
    }

    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        let _ = self.gather_tx.send(state);
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        tracing::info!(
            session_id = "webrtc",
            event = "peer_connection_state",
            state = %state,
            "WebRTC PeerConnection state changed"
        );
        if state == RTCPeerConnectionState::Connected {
            let track_opt = self.remote_video_track.lock().clone();
            if let Some(track) = track_opt {
                let media_ssrc = track.ssrcs().await.first().copied().unwrap_or(0);
                if media_ssrc != 0
                    && track
                        .write_rtcp(vec![Box::new(PictureLossIndication {
                            sender_ssrc: 0,
                            media_ssrc,
                        })])
                        .await
                        .is_ok()
                {
                    self.pli_sent_count.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        let _ = self.state_tx.send(state);
    }

    async fn on_data_channel(&self, dc: Arc<dyn DataChannel>) {
        let label = dc.label().await.unwrap_or_default();
        let slot = if label == DC_INPUT_UNRELIABLE {
            Arc::clone(&self.dc_unreliable)
        } else if label == DC_INPUT_RELIABLE {
            Arc::clone(&self.dc_reliable)
        } else if label == DC_FILE_TRANSFER {
            Arc::clone(&self.dc_file)
        } else {
            return;
        };
        spawn_dc_poll_loop(
            Arc::clone(&self.runtime),
            dc,
            slot,
            Arc::clone(&self.input_state),
            self.incoming_tx.clone(),
        );
    }

    async fn on_track(&self, track: Arc<dyn TrackRemote>) {
        if track.kind().await != RtpCodecKind::Video {
            return;
        }
        *self.remote_video_track.lock() = Some(Arc::clone(&track));
        let media_ssrc = track.ssrcs().await.first().copied().unwrap_or(0);
        let video_queue = Arc::clone(&self.video_queue);
        let video_notify = Arc::clone(&self.video_notify);
        let dropped_frames = Arc::clone(&self.video_dropped_frames);
        let rx_frames = Arc::clone(&self.video_rx_frames);
        let pli_sent_count = Arc::clone(&self.pli_sent_count);
        let dc_reliable = Arc::clone(&self.dc_reliable);

        self.runtime.spawn(Box::pin(async move {
            let mut assembler = H264RtpFrameAssembler::new();
            let mut last_pli_at: Option<Instant> = None;

            if media_ssrc != 0
                && track
                    .write_rtcp(vec![Box::new(PictureLossIndication {
                        sender_ssrc: 0,
                        media_ssrc,
                    })])
                    .await
                    .is_ok()
            {
                pli_sent_count.fetch_add(1, Ordering::Relaxed);
                last_pli_at = Some(Instant::now());
            }

            while let Some(evt) = track.poll().await {
                let TrackRemoteEvent::OnRtpPacket(pkt) = evt else {
                    continue;
                };

                let res = assembler.push_packet(&pkt);
                if res.dropped_corrupted {
                    dropped_frames.fetch_add(1, Ordering::Relaxed);
                }

                if res.request_keyframe {
                    let now = Instant::now();
                    let throttle_ok = last_pli_at
                        .map(|t| now.duration_since(t) >= Duration::from_millis(200))
                        .unwrap_or(true);
                    if throttle_ok {
                        if media_ssrc != 0 {
                            let _ = track
                                .write_rtcp(vec![Box::new(PictureLossIndication {
                                    sender_ssrc: 0,
                                    media_ssrc,
                                })])
                                .await;
                            pli_sent_count.fetch_add(1, Ordering::Relaxed);
                        }
                        let dc_opt = dc_reliable.lock().clone();
                        if let Some(dc) = dc_opt {
                            if let Ok(payload) = encode_message(&WireMessage::RequestKeyframe) {
                                let _ = dc.send(BytesMut::from(payload.as_slice())).await;
                            }
                        }
                        last_pli_at = Some(now);
                    }
                }

                if let Some(frame) = res.frame {
                    if video_queue.push_latest(frame) {
                        dropped_frames.fetch_add(1, Ordering::Relaxed);
                    }
                    rx_frames.fetch_add(1, Ordering::Relaxed);
                    video_notify.notify_one();
                }
            }
        }));
    }
}

/// WebRTC peer transport implementing `SessionTransport` with DTLS/SRTP, 2 input DataChannels,
/// and H.264 RTP media track support.
pub struct WebRtcTransport {
    runtime: Arc<dyn Runtime>,
    pc: Arc<dyn PeerConnection>,
    dc_unreliable: Arc<Mutex<Option<Arc<dyn DataChannel>>>>,
    dc_reliable: Arc<Mutex<Option<Arc<dyn DataChannel>>>>,
    dc_file: Arc<Mutex<Option<Arc<dyn DataChannel>>>>,
    input_state: Arc<InputChannelState>,
    ice_rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<RTCIceCandidateInit>>,
    state_rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<RTCPeerConnectionState>>,
    gather_rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<RTCIceGatheringState>>,
    incoming_rx: tokio::sync::Mutex<mpsc::Receiver<WireMessage>>,
    incoming_tx: mpsc::Sender<WireMessage>,
    route_info: Arc<Mutex<IceRouteInfo>>,
    fps: AtomicU32,
    rtt_ms: AtomicU32,
    remote_video_track: Arc<Mutex<Option<Arc<dyn TrackRemote>>>>,
    video_queue: Arc<LatestQueue<IncomingVideoFrame>>,
    video_notify: Arc<Notify>,
    video_dropped_frames: Arc<AtomicU64>,
    video_rx_frames: Arc<AtomicU64>,
    pli_sent_count: Arc<AtomicU64>,
}

impl WebRtcTransport {
    /// Creates a new `WebRtcTransport` using the default Tokio runtime.
    pub async fn new(
        cfg: &LocalRuntimeConfig,
        force_relay: bool,
        udp_addrs: Vec<String>,
    ) -> Result<Self, NetworkError> {
        let rt = default_runtime()
            .ok_or_else(|| NetworkError::WebRtc("default Tokio runtime unavailable".into()))?;
        Self::with_runtime(cfg, force_relay, rt, udp_addrs).await
    }

    /// Creates a `WebRtcTransport` with an explicit `Runtime` (e.g. `MockRuntime` in tests).
    pub async fn with_runtime(
        cfg: &LocalRuntimeConfig,
        force_relay: bool,
        runtime: Arc<dyn Runtime>,
        udp_addrs: Vec<String>,
    ) -> Result<Self, NetworkError> {
        let mut media = MediaEngine::default();
        media
            .register_codec(h264_mode1_codec_parameters(), RtpCodecKind::Video)
            .map_err(|e| NetworkError::WebRtc(format!("register H264 codec failed: {e}")))?;
        media
            .register_codec(
                RTCRtpCodecParameters {
                    rtp_codec: RTCRtpCodec {
                        mime_type: MIME_TYPE_RTX.to_owned(),
                        clock_rate: H264_CLOCK_RATE,
                        channels: 0,
                        sdp_fmtp_line: format!("apt={H264_PAYLOAD_TYPE}"),
                        rtcp_feedback: vec![],
                    },
                    payload_type: H264_RTX_PAYLOAD_TYPE,
                },
                RtpCodecKind::Video,
            )
            .map_err(|e| NetworkError::WebRtc(format!("register RTX codec failed: {e}")))?;

        let registry = register_default_interceptors(Registry::new(), &mut media)
            .map_err(|e| NetworkError::WebRtc(format!("register interceptors failed: {e}")))?;
        let registry = registry.with(
            Slot::from(14_000),
            RtcpKeyframeForwarderBuilder::new().build(),
        );

        let rtc_cfg = build_rtc_configuration(cfg, force_relay);
        let (ice_tx, ice_rx) = mpsc::unbounded_channel();
        let (state_tx, state_rx) = mpsc::unbounded_channel();
        let (gather_tx, gather_rx) = mpsc::unbounded_channel();
        let (incoming_tx, incoming_rx) = mpsc::channel(256);

        let dc_unreliable = Arc::new(Mutex::new(None));
        let dc_reliable = Arc::new(Mutex::new(None));
        let dc_file = Arc::new(Mutex::new(None));
        let input_state = Arc::new(InputChannelState::default());
        let remote_video_track = Arc::new(Mutex::new(None));
        let video_queue = LatestQueue::new(2);
        let video_notify = Arc::new(Notify::new());
        let video_dropped_frames = Arc::new(AtomicU64::new(0));
        let video_rx_frames = Arc::new(AtomicU64::new(0));
        let pli_sent_count = Arc::new(AtomicU64::new(0));
        let local_interfaces = Arc::new(enumerate_network_interfaces());

        let handler = Arc::new(PeerEvents {
            runtime: Arc::clone(&runtime),
            local_interfaces,
            ice_tx,
            state_tx,
            gather_tx,
            dc_unreliable: Arc::clone(&dc_unreliable),
            dc_reliable: Arc::clone(&dc_reliable),
            dc_file: Arc::clone(&dc_file),
            input_state: Arc::clone(&input_state),
            incoming_tx: incoming_tx.clone(),
            remote_video_track: Arc::clone(&remote_video_track),
            video_queue: Arc::clone(&video_queue),
            video_notify: Arc::clone(&video_notify),
            video_dropped_frames: Arc::clone(&video_dropped_frames),
            video_rx_frames: Arc::clone(&video_rx_frames),
            pli_sent_count: Arc::clone(&pli_sent_count),
        });

        let setting_engine = SettingEngineBuilder::new()
            .with_multicast_dns_mode(rtc::ice::mdns::MulticastDnsMode::Disabled)
            .build();

        let mut builder = PeerConnectionBuilder::new()
            .with_configuration(rtc_cfg)
            .with_setting_engine(setting_engine)
            .with_media_engine(media)
            .with_interceptor_registry(registry)
            .with_handler(handler)
            .with_runtime(Arc::clone(&runtime));

        if !udp_addrs.is_empty() {
            builder = builder.with_udp_addrs(udp_addrs);
        }

        let pc: Arc<dyn PeerConnection> = Arc::new(
            builder
                .build()
                .await
                .map_err(|e| NetworkError::WebRtc(format!("PeerConnection build failed: {e}")))?,
        );

        Ok(Self {
            runtime,
            pc,
            dc_unreliable,
            dc_reliable,
            dc_file,
            input_state,
            ice_rx: tokio::sync::Mutex::new(ice_rx),
            state_rx: tokio::sync::Mutex::new(state_rx),
            gather_rx: tokio::sync::Mutex::new(gather_rx),
            incoming_rx: tokio::sync::Mutex::new(incoming_rx),
            incoming_tx,
            route_info: Arc::new(Mutex::new(IceRouteInfo::default())),
            fps: AtomicU32::new(0),
            rtt_ms: AtomicU32::new(0),
            remote_video_track,
            video_queue,
            video_notify,
            video_dropped_frames,
            video_rx_frames,
            pli_sent_count,
        })
    }

    /// Attaches an H.264 RTP video sender track (`packetization-mode=1`) before creating Offer.
    pub async fn attach_h264_video_track(&self) -> Result<Arc<H264VideoSender>, NetworkError> {
        static SSRC_COUNTER: AtomicU32 = AtomicU32::new(1);
        let seed = RandomState::new().build_hasher().finish() as u32;
        let seq = SSRC_COUNTER.fetch_add(1, Ordering::Relaxed);
        let ssrc = (seed ^ seq.wrapping_mul(0x9E37_79B9)) | 1;
        let track = build_h264_local_track(ssrc)?;
        let sender = self
            .pc
            .add_track(Arc::clone(&track) as Arc<dyn TrackLocal>)
            .await
            .map_err(|e| NetworkError::WebRtc(format!("add H264 video track failed: {e}")))?;
        Ok(Arc::new(H264VideoSender::new(
            track,
            sender,
            ssrc,
            &self.runtime,
        )))
    }

    /// Pops the oldest frame from the Client's bounded `LatestQueue` (cap 2).
    pub fn pop_video_frame(&self) -> Option<IncomingVideoFrame> {
        self.video_queue.pop()
    }

    /// Waits up to `timeout` for an incoming reassembled Annex-B video frame on the Client.
    pub async fn wait_for_video_frame(&self, timeout: Duration) -> Option<IncomingVideoFrame> {
        if let Some(frame) = self.video_queue.pop() {
            return Some(frame);
        }
        let _ = tokio::time::timeout(timeout, self.video_notify.notified()).await;
        self.video_queue.pop()
    }

    pub fn video_notify_handle(&self) -> Arc<Notify> {
        Arc::clone(&self.video_notify)
    }

    pub fn video_dropped_frames(&self) -> u64 {
        self.video_dropped_frames.load(Ordering::Relaxed)
    }

    pub fn video_rx_frames(&self) -> u64 {
        self.video_rx_frames.load(Ordering::Relaxed)
    }

    pub fn pli_sent_count(&self) -> u64 {
        self.pli_sent_count.load(Ordering::Relaxed)
    }

    /// Sends an RTCP PictureLossIndication on the remote video track when available.
    pub async fn send_video_pli(&self) -> Result<(), NetworkError> {
        let track_opt = self.remote_video_track.lock().clone();
        let Some(track) = track_opt else {
            return Err(NetworkError::Closed);
        };
        let media_ssrc = track.ssrcs().await.first().copied().unwrap_or(0);
        if media_ssrc == 0 {
            return Err(NetworkError::WebRtc(
                "remote video track missing SSRC".into(),
            ));
        }
        track
            .write_rtcp(vec![Box::new(PictureLossIndication {
                sender_ssrc: 0,
                media_ssrc,
            })])
            .await
            .map_err(|e| NetworkError::WebRtc(format!("write_rtcp PLI failed: {e}")))?;
        self.pli_sent_count.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Sends a keyframe request over the reliable DataChannel as backup alongside RTCP PLI.
    pub async fn send_keyframe_request_backup(&self) -> Result<(), NetworkError> {
        self.send_control(&WireMessage::RequestKeyframe).await
    }

    /// Creates the 2 input DataChannels (`input-unreliable` and `input-reliable`) on the offerer side.
    pub async fn create_input_channels(&self) -> Result<(), NetworkError> {
        let unrel = self
            .pc
            .create_data_channel(
                DC_INPUT_UNRELIABLE,
                Some(RTCDataChannelInit {
                    ordered: false,
                    max_retransmits: Some(0),
                    ..Default::default()
                }),
            )
            .await
            .map_err(|e| NetworkError::WebRtc(format!("create input-unreliable failed: {e}")))?;

        spawn_dc_poll_loop(
            Arc::clone(&self.runtime),
            unrel,
            Arc::clone(&self.dc_unreliable),
            Arc::clone(&self.input_state),
            self.incoming_tx.clone(),
        );

        let rel = self
            .pc
            .create_data_channel(
                DC_INPUT_RELIABLE,
                Some(RTCDataChannelInit {
                    ordered: true,
                    ..Default::default()
                }),
            )
            .await
            .map_err(|e| NetworkError::WebRtc(format!("create input-reliable failed: {e}")))?;

        spawn_dc_poll_loop(
            Arc::clone(&self.runtime),
            rel,
            Arc::clone(&self.dc_reliable),
            Arc::clone(&self.input_state),
            self.incoming_tx.clone(),
        );

        let file_dc = self
            .pc
            .create_data_channel(
                DC_FILE_TRANSFER,
                Some(RTCDataChannelInit {
                    ordered: true,
                    ..Default::default()
                }),
            )
            .await
            .map_err(|e| NetworkError::WebRtc(format!("create file-transfer failed: {e}")))?;

        spawn_dc_poll_loop(
            Arc::clone(&self.runtime),
            file_dc,
            Arc::clone(&self.dc_file),
            Arc::clone(&self.input_state),
            self.incoming_tx.clone(),
        );

        Ok(())
    }

    /// Creates an SDP offer, sets it locally, and signs its DTLS fingerprints with `identity`.
    pub async fn create_signed_offer(
        &self,
        identity: &DeviceIdentity,
    ) -> Result<(String, String), NetworkError> {
        let offer = self
            .pc
            .create_offer(None)
            .await
            .map_err(|e| NetworkError::WebRtc(format!("create_offer failed: {e}")))?;
        self.pc
            .set_local_description(offer.clone())
            .await
            .map_err(|e| NetworkError::WebRtc(format!("set_local_description failed: {e}")))?;
        let sig_hex = sign_sdp_fingerprints(identity, &offer.sdp)?;
        Ok((offer.sdp, sig_hex))
    }

    /// Verifies remote Offer DTLS fingerprint signature, sets remote description, and returns signed Answer.
    pub async fn accept_signed_offer_and_create_answer(
        &self,
        identity: &DeviceIdentity,
        remote_pubkey_hex: &str,
        offer_sdp: &str,
        offer_dtls_sig_hex: &str,
    ) -> Result<(String, String), NetworkError> {
        verify_sdp_fingerprints(remote_pubkey_hex, offer_sdp, offer_dtls_sig_hex)?;
        let desc = RTCSessionDescription::offer(offer_sdp.to_string())
            .map_err(|e| NetworkError::WebRtc(format!("invalid offer SDP: {e}")))?;
        self.pc
            .set_remote_description(desc)
            .await
            .map_err(|e| NetworkError::WebRtc(format!("set_remote_description failed: {e}")))?;

        let answer = self
            .pc
            .create_answer(None)
            .await
            .map_err(|e| NetworkError::WebRtc(format!("create_answer failed: {e}")))?;
        self.pc
            .set_local_description(answer.clone())
            .await
            .map_err(|e| NetworkError::WebRtc(format!("set_local_description failed: {e}")))?;

        let sig_hex = sign_sdp_fingerprints(identity, &answer.sdp)?;
        Ok((answer.sdp, sig_hex))
    }

    /// Verifies remote Answer DTLS fingerprint signature and applies it to `PeerConnection`.
    pub async fn accept_signed_answer(
        &self,
        remote_pubkey_hex: &str,
        answer_sdp: &str,
        answer_dtls_sig_hex: &str,
    ) -> Result<(), NetworkError> {
        verify_sdp_fingerprints(remote_pubkey_hex, answer_sdp, answer_dtls_sig_hex)?;
        let desc = RTCSessionDescription::answer(answer_sdp.to_string())
            .map_err(|e| NetworkError::WebRtc(format!("invalid answer SDP: {e}")))?;
        self.pc
            .set_remote_description(desc)
            .await
            .map_err(|e| NetworkError::WebRtc(format!("set_remote_description failed: {e}")))?;
        Ok(())
    }

    /// Adds a trickle ICE candidate received from signaling and logs redacted diagnostic info.
    pub async fn add_ice_candidate(
        &self,
        candidate: RTCIceCandidateInit,
    ) -> Result<(), NetworkError> {
        let (kind, ip_family, scope, addr_fmt, port, proto) =
            parse_sdp_candidate_summary(&candidate.candidate);
        tracing::info!(
            session_id = "ice_diag",
            event = "ice_candidate_remote",
            kind = %kind,
            ip_family,
            scope = %scope,
            addr = %addr_fmt,
            port = %port,
            protocol = %proto,
            "Added remote ICE candidate"
        );
        self.pc
            .add_ice_candidate(candidate)
            .await
            .map_err(|e| NetworkError::WebRtc(format!("add_ice_candidate failed: {e}")))
    }

    /// Snapshots all ICE candidate pairs from `get_stats()` and logs state transitions & nominations.
    pub async fn log_ice_candidate_pairs(
        &self,
        seen_pairs: &mut HashMap<String, (String, bool)>,
        handshake_start: Instant,
        force_periodic: bool,
    ) {
        let report = self.pc.get_stats(Instant::now(), StatsSelector::None).await;
        let mut candidates: HashMap<String, String> = HashMap::new();
        for entry in report.iter() {
            match entry {
                RTCStatsReportEntry::LocalCandidate(c)
                | RTCStatsReportEntry::RemoteCandidate(c) => {
                    let kind = IceCandidateKind::from_webrtc_type(c.candidate_type);
                    let raw_ip = c.address.as_deref().unwrap_or("");
                    let (ip_fmt, _) = format_diagnostic_ip(raw_ip);
                    candidates.insert(
                        c.stats.id.clone(),
                        format!("{}:{}:{}", kind.label(), ip_fmt, c.port),
                    );
                }
                _ => {}
            }
        }

        let elapsed_ms = handshake_start.elapsed().as_millis() as u64;
        for pair in report.candidate_pairs() {
            let state_str = match pair.state {
                RTCStatsIceCandidatePairState::Frozen => "frozen",
                RTCStatsIceCandidatePairState::Waiting => "waiting",
                RTCStatsIceCandidatePairState::InProgress => "in-progress",
                RTCStatsIceCandidatePairState::Failed => "failed",
                RTCStatsIceCandidatePairState::Succeeded => "succeeded",
                _ => "unspecified",
            };
            let local_desc = candidates
                .get(&pair.local_candidate_id)
                .map(String::as_str)
                .unwrap_or(&pair.local_candidate_id);
            let remote_desc = candidates
                .get(&pair.remote_candidate_id)
                .map(String::as_str)
                .unwrap_or(&pair.remote_candidate_id);

            let prev = seen_pairs.get(&pair.stats.id).cloned();
            let state_changed = prev.as_ref().map(|(s, _)| s != state_str).unwrap_or(true);
            let newly_nominated =
                pair.nominated && !prev.as_ref().map(|(_, n)| *n).unwrap_or(false);

            if state_changed || force_periodic {
                tracing::info!(
                    session_id = "ice_diag",
                    event = "ice_pair_state",
                    elapsed_ms,
                    pair_id = %pair.stats.id,
                    local = %local_desc,
                    remote = %remote_desc,
                    state = state_str,
                    nominated = pair.nominated,
                    "ICE candidate pair state"
                );
            }
            if newly_nominated {
                tracing::info!(
                    session_id = "ice_diag",
                    event = "ice_pair_nominated",
                    elapsed_ms,
                    pair_id = %pair.stats.id,
                    local = %local_desc,
                    remote = %remote_desc,
                    state = state_str,
                    "ICE candidate pair nominated"
                );
            }
            seen_pairs.insert(
                pair.stats.id.clone(),
                (state_str.to_string(), pair.nominated),
            );
        }
    }

    /// Pops the next locally gathered ICE candidate if available.
    pub async fn recv_ice_candidate(&self) -> Option<RTCIceCandidateInit> {
        self.ice_rx.lock().await.recv().await
    }

    /// Drains all currently queued locally gathered ICE candidates without waiting.
    pub async fn drain_ice_candidates(&self) -> Vec<RTCIceCandidateInit> {
        let mut rx = self.ice_rx.lock().await;
        let mut out = Vec::new();
        while let Ok(c) = rx.try_recv() {
            out.push(c);
        }
        out
    }

    /// Receives the next peer connection state update.
    pub async fn recv_connection_state(&self) -> Option<RTCPeerConnectionState> {
        self.state_rx.lock().await.recv().await
    }

    /// Drains all queued peer connection state updates without blocking.
    pub async fn drain_connection_states(&self) -> Vec<RTCPeerConnectionState> {
        let mut rx = self.state_rx.lock().await;
        let mut out = Vec::new();
        while let Ok(st) = rx.try_recv() {
            out.push(st);
        }
        out
    }

    /// Receives the next ICE gathering state update.
    pub async fn recv_gathering_state(&self) -> Option<RTCIceGatheringState> {
        self.gather_rx.lock().await.recv().await
    }

    /// Receives the next decoded `WireMessage` from either input DataChannel.
    pub async fn recv_control(&self) -> Option<WireMessage> {
        self.incoming_rx.lock().await.recv().await
    }

    /// Non-blocking attempt to pop a decoded `WireMessage` from either input DataChannel.
    pub async fn try_recv_control(&self) -> Option<WireMessage> {
        self.incoming_rx.lock().await.try_recv().ok()
    }

    /// Returns whether both `input-unreliable` and `input-reliable` channels are open.
    pub fn input_channels_ready(&self) -> bool {
        self.dc_unreliable.lock().is_some() && self.dc_reliable.lock().is_some()
    }

    /// Negotiates Offer/Answer/Trickle-ICE over `SignalingClient` as the Offerer (Host).
    pub async fn negotiate_as_offerer(
        &self,
        signaling: &mut SignalingClient,
        identity: &DeviceIdentity,
        remote_pubkey_hex: &str,
    ) -> Result<(), NetworkError> {
        self.create_input_channels().await?;
        let (offer_sdp, dtls_sig_hex) = self.create_signed_offer(identity).await?;
        signaling
            .send(&SignalingMessage::Offer {
                sdp: offer_sdp,
                dtls_sig_hex,
            })
            .await?;

        loop {
            for cand in self.drain_ice_candidates().await {
                signaling
                    .send(&SignalingMessage::IceCandidate {
                        candidate: cand.candidate,
                        sdp_mid: cand.sdp_mid,
                        sdp_mline_index: cand.sdp_mline_index,
                    })
                    .await?;
            }

            let Some(msg) = signaling.recv().await? else {
                return Err(NetworkError::Closed);
            };
            match msg {
                SignalingMessage::Answer { sdp, dtls_sig_hex } => {
                    self.accept_signed_answer(remote_pubkey_hex, &sdp, &dtls_sig_hex)
                        .await?;
                    break;
                }
                SignalingMessage::IceCandidate {
                    candidate,
                    sdp_mid,
                    sdp_mline_index,
                } => {
                    self.add_ice_candidate(RTCIceCandidateInit {
                        candidate,
                        sdp_mid,
                        sdp_mline_index,
                        ..Default::default()
                    })
                    .await?;
                }
                SignalingMessage::Error { message } => {
                    return Err(NetworkError::Signaling(message));
                }
                SignalingMessage::Bye => return Err(NetworkError::Closed),
                _ => {}
            }
        }

        for cand in self.drain_ice_candidates().await {
            signaling
                .send(&SignalingMessage::IceCandidate {
                    candidate: cand.candidate,
                    sdp_mid: cand.sdp_mid,
                    sdp_mline_index: cand.sdp_mline_index,
                })
                .await?;
        }
        Ok(())
    }

    /// Negotiates Offer/Answer/Trickle-ICE over `SignalingClient` as the Answerer (Client).
    pub async fn negotiate_as_answerer(
        &self,
        signaling: &mut SignalingClient,
        identity: &DeviceIdentity,
        remote_pubkey_hex: &str,
        offer_sdp: &str,
        offer_dtls_sig_hex: &str,
    ) -> Result<(), NetworkError> {
        let (answer_sdp, dtls_sig_hex) = self
            .accept_signed_offer_and_create_answer(
                identity,
                remote_pubkey_hex,
                offer_sdp,
                offer_dtls_sig_hex,
            )
            .await?;
        signaling
            .send(&SignalingMessage::Answer {
                sdp: answer_sdp,
                dtls_sig_hex,
            })
            .await?;

        for cand in self.drain_ice_candidates().await {
            signaling
                .send(&SignalingMessage::IceCandidate {
                    candidate: cand.candidate,
                    sdp_mid: cand.sdp_mid,
                    sdp_mline_index: cand.sdp_mline_index,
                })
                .await?;
        }
        Ok(())
    }

    /// Full Trickle-ICE session establishment as Offerer (Host) until `PeerConnection` connects.
    pub async fn establish_as_offerer(
        &self,
        signaling: &mut SignalingClient,
        identity: &DeviceIdentity,
        remote_pubkey_hex: &str,
        timeout: Duration,
    ) -> Result<IceRouteInfo, NetworkError> {
        reset_ice_noise_counters();
        let handshake_start = Instant::now();
        let mut seen_pairs: HashMap<String, (String, bool)> = HashMap::new();

        self.create_input_channels().await?;
        let (offer_sdp, dtls_sig_hex) = self.create_signed_offer(identity).await?;
        signaling
            .send(&SignalingMessage::Offer {
                sdp: offer_sdp,
                dtls_sig_hex,
            })
            .await?;

        let mut ice_rx = self.ice_rx.lock().await;
        let mut state_rx = self.state_rx.lock().await;
        let deadline = tokio::time::sleep(timeout);
        tokio::pin!(deadline);
        let mut diag_tick = tokio::time::interval(Duration::from_millis(150));
        let mut last_periodic_log = Instant::now();

        let mut answer_applied = false;
        let mut connected = false;
        let mut pending_remote_ice = Vec::new();

        while !(answer_applied && connected) {
            tokio::select! {
                _ = &mut deadline => {
                    self.log_ice_candidate_pairs(&mut seen_pairs, handshake_start, true).await;
                    let total_pairs = seen_pairs.len();
                    let tried_pairs = seen_pairs
                        .values()
                        .filter(|(s, _)| s != "frozen" && s != "waiting")
                        .count();
                    let failed_pairs = seen_pairs.values().filter(|(s, _)| s == "failed").count();
                    let succeeded_pairs = seen_pairs
                        .values()
                        .filter(|(s, _)| s == "succeeded")
                        .count();
                    tracing::error!(
                        session_id = "ice_diag",
                        event = "ice_handshake_timeout",
                        role = "host",
                        elapsed_ms = handshake_start.elapsed().as_millis() as u64,
                        total_pairs,
                        tried_pairs,
                        failed_pairs,
                        succeeded_pairs,
                        "ICE/WebRTC host handshake timed out"
                    );
                    flush_ice_noise_warnings("webrtc");
                    return Err(NetworkError::WebRtc(format!(
                        "timed out waiting for WebRTC host connection (total_pairs={total_pairs}, tried={tried_pairs}, failed={failed_pairs})"
                    )));
                }
                _ = diag_tick.tick() => {
                    let periodic = last_periodic_log.elapsed() >= Duration::from_secs(2);
                    self.log_ice_candidate_pairs(&mut seen_pairs, handshake_start, periodic).await;
                    if periodic {
                        last_periodic_log = Instant::now();
                    }
                }
                maybe_cand = ice_rx.recv() => {
                    if let Some(cand) = maybe_cand {
                        signaling
                            .send(&SignalingMessage::IceCandidate {
                                candidate: cand.candidate,
                                sdp_mid: cand.sdp_mid,
                                sdp_mline_index: cand.sdp_mline_index,
                            })
                            .await?;
                    }
                }
                maybe_state = state_rx.recv() => {
                    match maybe_state {
                        Some(RTCPeerConnectionState::Connected) => {
                            connected = true;
                        }
                        Some(RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed) => {
                            return Err(NetworkError::WebRtc("WebRTC PeerConnection failed/closed during handshake".into()));
                        }
                        _ => {}
                    }
                }
                sig_res = signaling.recv() => {
                    let Some(msg) = sig_res? else {
                        return Err(NetworkError::Closed);
                    };
                    match msg {
                        SignalingMessage::Answer { sdp, dtls_sig_hex } => {
                            self.accept_signed_answer(remote_pubkey_hex, &sdp, &dtls_sig_hex).await?;
                            answer_applied = true;
                            for cand in pending_remote_ice.drain(..) {
                                let _ = self.add_ice_candidate(cand).await;
                            }
                        }
                        SignalingMessage::IceCandidate {
                            candidate,
                            sdp_mid,
                            sdp_mline_index,
                        } => {
                            let init = RTCIceCandidateInit {
                                candidate,
                                sdp_mid,
                                sdp_mline_index,
                                ..Default::default()
                            };
                            if answer_applied {
                                self.add_ice_candidate(init).await?;
                            } else {
                                pending_remote_ice.push(init);
                            }
                        }
                        SignalingMessage::Error { message } => {
                            return Err(NetworkError::Signaling(message));
                        }
                        SignalingMessage::Bye => return Err(NetworkError::Closed),
                        _ => {}
                    }
                }
            }
        }

        while let Ok(cand) = ice_rx.try_recv() {
            let _ = signaling
                .send(&SignalingMessage::IceCandidate {
                    candidate: cand.candidate,
                    sdp_mid: cand.sdp_mid,
                    sdp_mline_index: cand.sdp_mline_index,
                })
                .await;
        }
        drop(ice_rx);
        drop(state_rx);

        self.log_ice_candidate_pairs(&mut seen_pairs, handshake_start, false)
            .await;
        flush_ice_noise_warnings("webrtc");
        Ok(self.refresh_ice_route_info().await)
    }

    /// Full Trickle-ICE session establishment as Answerer (Client) until `PeerConnection` connects.
    pub async fn establish_as_answerer(
        &self,
        signaling: &mut SignalingClient,
        identity: &DeviceIdentity,
        remote_pubkey_hex: &str,
        offer_sdp: &str,
        offer_dtls_sig_hex: &str,
        timeout: Duration,
    ) -> Result<IceRouteInfo, NetworkError> {
        reset_ice_noise_counters();
        let handshake_start = Instant::now();
        let mut seen_pairs: HashMap<String, (String, bool)> = HashMap::new();

        let (answer_sdp, dtls_sig_hex) = self
            .accept_signed_offer_and_create_answer(
                identity,
                remote_pubkey_hex,
                offer_sdp,
                offer_dtls_sig_hex,
            )
            .await?;
        signaling
            .send(&SignalingMessage::Answer {
                sdp: answer_sdp,
                dtls_sig_hex,
            })
            .await?;

        let mut ice_rx = self.ice_rx.lock().await;
        let mut state_rx = self.state_rx.lock().await;
        let deadline = tokio::time::sleep(timeout);
        tokio::pin!(deadline);
        let mut diag_tick = tokio::time::interval(Duration::from_millis(150));
        let mut last_periodic_log = Instant::now();

        loop {
            tokio::select! {
                _ = &mut deadline => {
                    self.log_ice_candidate_pairs(&mut seen_pairs, handshake_start, true).await;
                    let total_pairs = seen_pairs.len();
                    let tried_pairs = seen_pairs
                        .values()
                        .filter(|(s, _)| s != "frozen" && s != "waiting")
                        .count();
                    let failed_pairs = seen_pairs.values().filter(|(s, _)| s == "failed").count();
                    let succeeded_pairs = seen_pairs
                        .values()
                        .filter(|(s, _)| s == "succeeded")
                        .count();
                    tracing::error!(
                        session_id = "ice_diag",
                        event = "ice_handshake_timeout",
                        role = "client",
                        elapsed_ms = handshake_start.elapsed().as_millis() as u64,
                        total_pairs,
                        tried_pairs,
                        failed_pairs,
                        succeeded_pairs,
                        "ICE/WebRTC client handshake timed out"
                    );
                    flush_ice_noise_warnings("webrtc");
                    return Err(NetworkError::WebRtc(format!(
                        "timed out waiting for WebRTC client connection (total_pairs={total_pairs}, tried={tried_pairs}, failed={failed_pairs})"
                    )));
                }
                _ = diag_tick.tick() => {
                    let periodic = last_periodic_log.elapsed() >= Duration::from_secs(2);
                    self.log_ice_candidate_pairs(&mut seen_pairs, handshake_start, periodic).await;
                    if periodic {
                        last_periodic_log = Instant::now();
                    }
                }
                maybe_cand = ice_rx.recv() => {
                    if let Some(cand) = maybe_cand {
                        signaling
                            .send(&SignalingMessage::IceCandidate {
                                candidate: cand.candidate,
                                sdp_mid: cand.sdp_mid,
                                sdp_mline_index: cand.sdp_mline_index,
                            })
                            .await?;
                    }
                }
                maybe_state = state_rx.recv() => {
                    match maybe_state {
                        Some(RTCPeerConnectionState::Connected) => break,
                        Some(RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed) => {
                            return Err(NetworkError::WebRtc("WebRTC PeerConnection failed/closed during handshake".into()));
                        }
                        _ => {}
                    }
                }
                sig_res = signaling.recv() => {
                    let Some(msg) = sig_res? else {
                        return Err(NetworkError::Closed);
                    };
                    match msg {
                        SignalingMessage::IceCandidate {
                            candidate,
                            sdp_mid,
                            sdp_mline_index,
                        } => {
                            self.add_ice_candidate(RTCIceCandidateInit {
                                candidate,
                                sdp_mid,
                                sdp_mline_index,
                                ..Default::default()
                            })
                            .await?;
                        }
                        SignalingMessage::Error { message } => {
                            return Err(NetworkError::Signaling(message));
                        }
                        SignalingMessage::Bye => return Err(NetworkError::Closed),
                        _ => {}
                    }
                }
            }
        }

        // Briefly flush any late ICE candidates so offerer finishes ICE check cleanly.
        tokio::time::sleep(Duration::from_millis(50)).await;
        while let Ok(cand) = ice_rx.try_recv() {
            let _ = signaling
                .send(&SignalingMessage::IceCandidate {
                    candidate: cand.candidate,
                    sdp_mid: cand.sdp_mid,
                    sdp_mline_index: cand.sdp_mline_index,
                })
                .await;
        }
        drop(ice_rx);
        drop(state_rx);

        self.log_ice_candidate_pairs(&mut seen_pairs, handshake_start, false)
            .await;
        flush_ice_noise_warnings("webrtc");
        Ok(self.refresh_ice_route_info().await)
    }

    /// Inspects the active selected ICE candidate pair to classify `Direct P2P` vs `Relay`.
    pub async fn refresh_ice_route_info(&self) -> IceRouteInfo {
        let Some(sctp) = self.pc.sctp().await else {
            return *self.route_info.lock();
        };
        let ice = sctp.transport().ice_transport();
        if let Ok(Some(pair)) = ice.get_selected_candidate_pair().await {
            let local_kind = IceCandidateKind::from_webrtc_type(pair.local().typ);
            let remote_kind = IceCandidateKind::from_webrtc_type(pair.remote().typ);
            let info = classify_candidate_pair(local_kind, remote_kind);
            *self.route_info.lock() = info;
            return info;
        }
        *self.route_info.lock()
    }

    pub fn ice_route_info(&self) -> IceRouteInfo {
        *self.route_info.lock()
    }

    pub fn update_stats(&self, fps: u32, rtt_ms: u32) {
        self.fps.store(fps, Ordering::Relaxed);
        self.rtt_ms.store(rtt_ms, Ordering::Relaxed);
    }

    pub fn input_channel_stats(&self) -> InputChannelStats {
        self.input_state.snapshot()
    }

    /// Toggles periodic `InputHeartbeat` transmission (intended for silence timeout tests).
    pub fn set_input_heartbeat_paused(&self, paused: bool) {
        self.input_state
            .pause_input_heartbeat
            .store(paused, Ordering::Release);
    }

    /// Sends a `MouseButton` event together with its exact pointer coordinate `(x_norm, y_norm)`
    /// sequentially over `input-reliable` so the click/release cannot race ahead of `input-unreliable`.
    pub async fn send_mouse_button_at(
        &self,
        button: MouseButton,
        state: ButtonState,
        pos: Option<(u16, u16)>,
    ) -> Result<(), NetworkError> {
        let now = self.runtime.now();
        let buffered = {
            let mut coalescer = self.input_state.coalescer.lock();
            coalescer.force_flush(now)
        };
        let resolved_pos = pos.or(buffered);
        self.flush_move_on_reliable(resolved_pos, "MouseMoveWithButtonReliable")
            .await?;

        let rel_dc = self
            .dc_reliable
            .lock()
            .clone()
            .ok_or(NetworkError::Closed)?;
        let msg = WireMessage::Input(InputEvent::MouseButton { button, state });
        let payload = encode_message(&msg)?;
        rel_dc
            .send(BytesMut::from(payload.as_slice()))
            .await
            .map_err(|e| NetworkError::WebRtc(format!("DataChannel send failed: {e}")))?;

        let tx_total = self
            .input_state
            .reliable_tx_packets
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        tracing::debug!(
            session_id = "input",
            event = "input_packet_tx",
            channel = DC_INPUT_RELIABLE,
            kind = wire_message_kind_label(&msg),
            tx_total,
            "Sent MouseButton over reliable DataChannel"
        );
        if state == ButtonState::Released {
            self.input_state.coalescer.lock().reset_cooldown();
        }
        Ok(())
    }

    async fn flush_move_on_reliable(
        &self,
        pos: Option<(u16, u16)>,
        kind: &'static str,
    ) -> Result<(), NetworkError> {
        let Some((x_norm, y_norm)) = pos else {
            return Ok(());
        };
        let rel_dc_opt = self.dc_reliable.lock().clone();
        if let Some(rel_dc) = rel_dc_opt {
            let move_msg = WireMessage::Input(InputEvent::MouseMove { x_norm, y_norm });
            let payload = encode_message(&move_msg)?;
            rel_dc
                .send(BytesMut::from(payload.as_slice()))
                .await
                .map_err(|e| {
                    NetworkError::WebRtc(format!("DataChannel reliable move flush failed: {e}"))
                })?;
            let tx_total = self
                .input_state
                .reliable_tx_packets
                .fetch_add(1, Ordering::Relaxed)
                + 1;
            tracing::debug!(
                session_id = "input",
                event = "input_packet_tx",
                channel = DC_INPUT_RELIABLE,
                kind,
                tx_total,
                "Flushed pre-button MouseMove over reliable DataChannel for strict ordering"
            );
        }
        Ok(())
    }

    pub async fn close(&self) -> Result<(), NetworkError> {
        *self.dc_unreliable.lock() = None;
        *self.dc_reliable.lock() = None;
        *self.dc_file.lock() = None;
        self.input_state
            .unreliable_pump_running
            .store(false, Ordering::Release);
        self.input_state
            .reliable_watchdog_running
            .store(false, Ordering::Release);
        log_input_channel_stats("transport_close", self.input_channel_stats());
        flush_ice_noise_warnings("webrtc");
        self.pc
            .close()
            .await
            .map_err(|e| NetworkError::WebRtc(format!("PeerConnection close failed: {e}")))
    }
}

fn parse_sdp_candidate_summary(
    cand_str: &str,
) -> (String, &'static str, &'static str, String, String, String) {
    // Format: "candidate:<foundation> <component> <proto> <priority> <ip> <port> typ <type> ..."
    let tokens: Vec<&str> = cand_str.split_whitespace().collect();
    if tokens.len() < 8 {
        return (
            "unknown".to_string(),
            "unknown",
            "unknown",
            "unknown".to_string(),
            "0".to_string(),
            "unknown".to_string(),
        );
    }
    let proto = tokens[2].to_ascii_lowercase();
    let ip_family = if tokens[4].contains(':') {
        "udp6"
    } else {
        "udp4"
    };
    let (addr_fmt, scope) = format_diagnostic_ip(tokens[4]);
    let port = tokens[5].to_string();
    let kind = if let Some(pos) = tokens.iter().position(|&t| t == "typ") {
        tokens
            .get(pos + 1)
            .copied()
            .unwrap_or("unknown")
            .to_string()
    } else {
        "unknown".to_string()
    };
    (kind, ip_family, scope, addr_fmt, port, proto)
}

impl SessionTransport for WebRtcTransport {
    async fn send_control(&self, msg: &WireMessage) -> Result<(), NetworkError> {
        let now = self.runtime.now();
        let button_event = extract_mouse_button(msg);

        // Flush any buffered MouseMove over input-reliable BEFORE MouseButton so cursor position
        // and Down/Up share the exact same ordered SCTP stream without cross-channel reordering.
        if button_event.is_some() {
            let pending = {
                let mut coalescer = self.input_state.coalescer.lock();
                coalescer.force_flush(now)
            };
            self.flush_move_on_reliable(pending, "MouseMovePreButtonReliableFlush")
                .await?;
        }

        let outbound_msg = if let WireMessage::Input(InputEvent::MouseMove { x_norm, y_norm }) = msg
        {
            let flushed = {
                let mut coalescer = self.input_state.coalescer.lock();
                let res = coalescer.push(*x_norm, *y_norm, now);
                self.input_state
                    .unreliable_coalesced_moves
                    .store(coalescer.coalesced_count(), Ordering::Relaxed);
                res
            };
            let Some((fx, fy)) = flushed else {
                tracing::debug!(
                    session_id = "input",
                    event = "input_mouse_move_coalesced",
                    channel = DC_INPUT_UNRELIABLE,
                    coalesced_total = self
                        .input_state
                        .unreliable_coalesced_moves
                        .load(Ordering::Relaxed),
                    "Buffered MouseMove into 16 ms coalescing window"
                );
                return Ok(());
            };
            WireMessage::Input(InputEvent::MouseMove {
                x_norm: fx,
                y_norm: fy,
            })
        } else {
            msg.clone()
        };

        let channel = classify_wire_message_channel(&outbound_msg);
        let dc_opt = if is_file_transfer_message(&outbound_msg) {
            self.dc_file
                .lock()
                .clone()
                .or_else(|| self.dc_reliable.lock().clone())
        } else {
            match channel {
                InputChannelKind::Unreliable => self.dc_unreliable.lock().clone(),
                InputChannelKind::Reliable => self.dc_reliable.lock().clone(),
            }
        };

        let Some(dc) = dc_opt else {
            if channel == InputChannelKind::Unreliable {
                self.input_state
                    .unreliable_tx_dropped_not_ready
                    .fetch_add(1, Ordering::Relaxed);
                return Ok(());
            }
            return Err(NetworkError::Closed);
        };

        let payload = encode_message(&outbound_msg)?;
        dc.send(BytesMut::from(payload.as_slice()))
            .await
            .map_err(|e| NetworkError::WebRtc(format!("DataChannel send failed: {e}")))?;

        let tx_total = match channel {
            InputChannelKind::Unreliable => {
                if matches!(outbound_msg, WireMessage::InputHeartbeat { .. }) {
                    self.input_state
                        .unreliable_heartbeat_tx
                        .fetch_add(1, Ordering::Relaxed);
                }
                self.input_state
                    .unreliable_tx_packets
                    .fetch_add(1, Ordering::Relaxed)
                    + 1
            }
            InputChannelKind::Reliable => {
                self.input_state
                    .reliable_tx_packets
                    .fetch_add(1, Ordering::Relaxed)
                    + 1
            }
        };
        tracing::debug!(
            session_id = "input",
            event = "input_packet_tx",
            channel = channel.label(),
            kind = wire_message_kind_label(&outbound_msg),
            tx_total,
            "Sent input/control message over WebRTC DataChannel"
        );

        // Reset the 16 ms cooldown after MouseButton::Released so the next post-release
        // MouseMove transmits with 0 ms delay (no unreliable flush needed after reliable release).
        if let Some((button, ButtonState::Released)) = button_event {
            tracing::debug!(
                session_id = "input",
                event = "mouse_button_release_tx",
                channel = channel.label(),
                button = ?button,
                "Sent MouseButton::Up over reliable DataChannel"
            );
            self.input_state.coalescer.lock().reset_cooldown();
        }
        Ok(())
    }

    fn stats(&self) -> TransportStats {
        TransportStats {
            fps: self.fps.load(Ordering::Relaxed),
            rtt_ms: self.rtt_ms.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_and_verifies_sdp_fingerprints_and_rejects_tamper() {
        let id = DeviceIdentity::generate();
        let sdp = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\na=fingerprint:sha-256 AA:BB:CC:DD\r\n";
        let sig = sign_sdp_fingerprints(&id, sdp).expect("sign sdp");

        verify_sdp_fingerprints(&id.public_key_hex(), sdp, &sig).expect("verify ok");

        let tampered_sdp =
            "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\na=fingerprint:sha-256 11:22:33:44\r\n";
        assert!(verify_sdp_fingerprints(&id.public_key_hex(), tampered_sdp, &sig).is_err());

        let other = DeviceIdentity::generate();
        assert!(verify_sdp_fingerprints(&other.public_key_hex(), sdp, &sig).is_err());
    }
}
