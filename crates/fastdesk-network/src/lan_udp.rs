use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use fastdesk_protocol::{decode_message, encode_message, WireMessage};
use tokio::net::UdpSocket;
use tokio::sync::Mutex;

use crate::packetizer::{
    packetize_control_into, PacketHeader, KIND_CONTROL, KIND_VIDEO_CHUNK, PACKET_HEADER_BYTES,
};
use crate::{NetworkError, SessionTransport, TransportStats};

/// Incoming datagram decoded by `LanUdpTransport::recv_datagram`.
pub enum IncomingPacket<'a> {
    VideoChunk {
        header: PacketHeader,
        payload: &'a [u8],
    },
    Control(WireMessage),
}

/// Week 1 LAN UDP transport implementing `SessionTransport`.
pub struct LanUdpTransport {
    socket: Arc<UdpSocket>,
    peer: Mutex<Option<SocketAddr>>,
    control_scratch: Mutex<Vec<u8>>,
    video_scratch: Mutex<Vec<u8>>,
    fps: AtomicU32,
    rtt_ms: AtomicU32,
}

impl LanUdpTransport {
    /// Binds a UDP socket on `bind_addr` with an optional pre-connected `peer`.
    pub async fn bind(
        bind_addr: SocketAddr,
        peer: Option<SocketAddr>,
    ) -> Result<Self, NetworkError> {
        let socket = UdpSocket::bind(bind_addr).await?;
        Ok(Self {
            socket: Arc::new(socket),
            peer: Mutex::new(peer),
            control_scratch: Mutex::new(Vec::with_capacity(256)),
            video_scratch: Mutex::new(Vec::with_capacity(1200)),
            fps: AtomicU32::new(0),
            rtt_ms: AtomicU32::new(0),
        })
    }

    pub fn local_addr(&self) -> Result<SocketAddr, NetworkError> {
        Ok(self.socket.local_addr()?)
    }

    pub async fn set_peer(&self, addr: Option<SocketAddr>) {
        *self.peer.lock().await = addr;
    }

    pub async fn peer(&self) -> Option<SocketAddr> {
        *self.peer.lock().await
    }

    pub fn update_stats(&self, fps: u32, rtt_ms: u32) {
        self.fps.store(fps, Ordering::Relaxed);
        self.rtt_ms.store(rtt_ms, Ordering::Relaxed);
    }

    /// Sends a `WireMessage` directly to `target` (used before `peer` is locked in).
    pub async fn send_control_to(
        &self,
        target: SocketAddr,
        msg: &WireMessage,
    ) -> Result<(), NetworkError> {
        let encoded = encode_message(msg)?;
        let mut scratch = self.control_scratch.lock().await;
        let datagram = packetize_control_into(&encoded, &mut scratch);
        self.socket.send_to(datagram, target).await?;
        Ok(())
    }

    /// Packetizes and sends an encoded video frame over UDP to the active peer with zero per-frame allocations.
    pub async fn send_video_frame(
        &self,
        frame_id: u64,
        timestamp_us: u64,
        is_keyframe: bool,
        payload: &[u8],
    ) -> Result<(), NetworkError> {
        let Some(target) = *self.peer.lock().await else {
            return Err(NetworkError::Closed);
        };
        if payload.is_empty() {
            return Ok(());
        }

        let total_chunks = payload
            .len()
            .div_ceil(crate::packetizer::MAX_VIDEO_CHUNK_BYTES);
        let Ok(total_chunks_u16) = u16::try_from(total_chunks) else {
            return Ok(());
        };

        let mut scratch = self.video_scratch.lock().await;
        scratch.resize(crate::packetizer::MAX_UDP_DATAGRAM_BYTES, 0);

        for (idx, chunk) in payload
            .chunks(crate::packetizer::MAX_VIDEO_CHUNK_BYTES)
            .enumerate()
        {
            let header = PacketHeader {
                kind: KIND_VIDEO_CHUNK,
                is_keyframe,
                frame_id,
                timestamp_us,
                chunk_idx: idx as u16,
                total_chunks: total_chunks_u16,
            };
            header.write_to(&mut scratch[..PACKET_HEADER_BYTES]);
            let end = PACKET_HEADER_BYTES + chunk.len();
            scratch[PACKET_HEADER_BYTES..end].copy_from_slice(chunk);
            self.socket.send_to(&scratch[..end], target).await?;
        }
        Ok(())
    }

    /// Receives one UDP datagram into `recv_buf` and parses its header.
    pub async fn recv_from<'a>(
        &self,
        recv_buf: &'a mut [u8],
    ) -> Result<(SocketAddr, Option<IncomingPacket<'a>>), NetworkError> {
        let (len, from) = self.socket.recv_from(recv_buf).await?;
        let data = &recv_buf[..len];
        let Some(header) = PacketHeader::parse(data) else {
            return Ok((from, None));
        };
        let payload = &data[PACKET_HEADER_BYTES..];

        match header.kind {
            KIND_VIDEO_CHUNK => Ok((from, Some(IncomingPacket::VideoChunk { header, payload }))),
            KIND_CONTROL => {
                let msg = decode_message(payload)?;
                Ok((from, Some(IncomingPacket::Control(msg))))
            }
            _ => Ok((from, None)),
        }
    }
}

impl SessionTransport for LanUdpTransport {
    async fn send_control(&self, msg: &WireMessage) -> Result<(), NetworkError> {
        let Some(target) = *self.peer.lock().await else {
            return Err(NetworkError::Closed);
        };
        self.send_control_to(target, msg).await
    }

    fn stats(&self) -> TransportStats {
        TransportStats {
            fps: self.fps.load(Ordering::Relaxed),
            rtt_ms: self.rtt_ms.load(Ordering::Relaxed),
        }
    }
}
