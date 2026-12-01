pub mod lan_udp;
pub mod packetizer;
pub mod reassembler;
pub mod signaling;

use fastdesk_protocol::WireMessage;
use thiserror::Error;

pub use lan_udp::{IncomingPacket, LanUdpTransport};
pub use packetizer::{PacketHeader, MAX_UDP_DATAGRAM_BYTES};
pub use reassembler::{FrameReassembler, ReassembleStatus};
pub use signaling::SignalingClient;

/// Transport-level errors for LAN UDP and WebRTC sessions.
#[derive(Debug, Error)]
pub enum NetworkError {
    #[error("I/O failure: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol failure: {0}")]
    Protocol(#[from] fastdesk_protocol::ProtocolError),
    #[error("signaling error: {0}")]
    Signaling(String),
    #[error("connection closed")]
    Closed,
}

/// Basic runtime transport metrics displayed in the Week 1 HUD.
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
