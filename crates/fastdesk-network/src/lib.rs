pub mod file_transfer;
pub mod ice_info;
pub mod lan_udp;
pub mod packetizer;
pub mod reassembler;
pub mod signaling;
pub mod webrtc_peer;
pub mod webrtc_video;

use fastdesk_protocol::WireMessage;
use thiserror::Error;

pub use file_transfer::{
    AsyncFileTransferPeer, FileTransferPeer, FileTransferUiUpdate, PendingFileOffer,
};
pub use ice_info::{
    classify_candidate_pair, enumerate_network_interfaces, format_diagnostic_ip,
    log_startup_network_interfaces, lookup_interface_for_ip, probe_nat_mapping,
    select_ice_bind_addrs, ConnectionMode, IceCandidateKind, IceRouteInfo, NatProbeResult,
    NetworkInterfaceInfo,
};
pub use lan_udp::{IncomingPacket, LanUdpTransport};
pub use packetizer::{PacketHeader, MAX_UDP_DATAGRAM_BYTES};
pub use reassembler::{FrameReassembler, ReassembleStatus};
pub use signaling::{build_room_ws_url, LocalSignalingServer, SignalingClient};
pub use webrtc_peer::{
    sign_sdp_fingerprints, verify_sdp_fingerprints, InputChannelStats, WebRtcTransport,
    DC_FILE_TRANSFER, DC_INPUT_RELIABLE, DC_INPUT_UNRELIABLE,
};
pub use webrtc_video::{
    clamp_video_bitrate_bps, H264RtpFrameAssembler, H264SamplePreparer, H264VideoSender,
    IncomingVideoFrame, DEFAULT_VIDEO_BITRATE_BPS, MAX_VIDEO_BITRATE_BPS, MIN_VIDEO_BITRATE_BPS,
};

/// Transport-level errors for LAN UDP and WebRTC sessions.
#[derive(Debug, Error)]
pub enum NetworkError {
    #[error("I/O failure: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol failure: {0}")]
    Protocol(#[from] fastdesk_protocol::ProtocolError),
    #[error("signaling error: {0}")]
    Signaling(String),
    #[error("webrtc error: {0}")]
    WebRtc(String),
    #[error("authentication error: {0}")]
    Auth(String),
    #[error("connection closed")]
    Closed,
}

/// Basic runtime transport metrics displayed in the Week 1/2 HUD.
#[derive(Debug, Clone, Copy, Default)]
pub struct TransportStats {
    pub fps: u32,
    pub rtt_ms: u32,
}

/// Transport abstraction allowing Week 1 LAN UDP to be swapped for webrtc-rs in Week 2.
pub trait SessionTransport: Send + Sync {
    fn send_control(
        &self,
        msg: &WireMessage,
    ) -> impl std::future::Future<Output = Result<(), NetworkError>> + Send;

    fn stats(&self) -> TransportStats;
}
