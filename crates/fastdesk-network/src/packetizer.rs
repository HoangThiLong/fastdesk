/// Maximum UDP datagram size kept safely below Ethernet/Wi-Fi MTU.
pub const MAX_UDP_DATAGRAM_BYTES: usize = 1200;

/// Fixed 24-byte header preceding each video chunk or control packet.
pub const PACKET_HEADER_BYTES: usize = 24;

/// Maximum video payload bytes carried in a single UDP datagram.
pub const MAX_VIDEO_CHUNK_BYTES: usize = MAX_UDP_DATAGRAM_BYTES - PACKET_HEADER_BYTES;

const MAGIC: [u8; 2] = *b"FD";
pub const KIND_VIDEO_CHUNK: u8 = 0x01;
pub const KIND_CONTROL: u8 = 0x02;
const FLAG_KEYFRAME: u8 = 0x01;

/// Parsed 24-byte FastDesk UDP packet header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketHeader {
    pub kind: u8,
    pub is_keyframe: bool,
    pub frame_id: u64,
    pub timestamp_us: u64,
    pub chunk_idx: u16,
    pub total_chunks: u16,
}

impl PacketHeader {
    /// Encodes the header into the first 24 bytes of `dst`.
    pub fn write_to(&self, dst: &mut [u8]) {
        debug_assert!(dst.len() >= PACKET_HEADER_BYTES);
        dst[0..2].copy_from_slice(&MAGIC);
        dst[2] = self.kind;
        dst[3] = if self.is_keyframe { FLAG_KEYFRAME } else { 0 };
        dst[4..12].copy_from_slice(&self.frame_id.to_le_bytes());
        dst[12..20].copy_from_slice(&self.timestamp_us.to_le_bytes());
        dst[20..22].copy_from_slice(&self.chunk_idx.to_le_bytes());
        dst[22..24].copy_from_slice(&self.total_chunks.to_le_bytes());
    }

    /// Parses a 24-byte header from `src`, returning `None` if invalid.
    pub fn parse(src: &[u8]) -> Option<Self> {
        if src.len() < PACKET_HEADER_BYTES || src[0..2] != MAGIC {
            return None;
        }
        let kind = src[2];
        let is_keyframe = (src[3] & FLAG_KEYFRAME) != 0;
        let frame_id = u64::from_le_bytes(src[4..12].try_into().ok()?);
        let timestamp_us = u64::from_le_bytes(src[12..20].try_into().ok()?);
        let chunk_idx = u16::from_le_bytes(src[20..22].try_into().ok()?);
        let total_chunks = u16::from_le_bytes(src[22..24].try_into().ok()?);
        Some(Self {
            kind,
            is_keyframe,
            frame_id,
            timestamp_us,
            chunk_idx,
            total_chunks,
        })
    }
}

/// Splits an encoded video frame into `<= 1200`-byte datagrams using a reusable scratch buffer.
pub fn packetize_video_frame<F>(
    frame_id: u64,
    timestamp_us: u64,
    is_keyframe: bool,
    payload: &[u8],
    scratch: &mut Vec<u8>,
    mut emit: F,
) where
    F: FnMut(&[u8]),
{
    if payload.is_empty() {
        return;
    }

    let total_chunks = payload.len().div_ceil(MAX_VIDEO_CHUNK_BYTES);
    let Ok(total_chunks_u16) = u16::try_from(total_chunks) else {
        tracing::warn!(
            session_id = "network",
            event = "frame_too_large",
            bytes = payload.len(),
            "Encoded frame exceeds u16 chunk limit"
        );
        return;
    };

    scratch.resize(MAX_UDP_DATAGRAM_BYTES, 0);

    for (idx, chunk) in payload.chunks(MAX_VIDEO_CHUNK_BYTES).enumerate() {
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
        emit(&scratch[..end]);
    }
}

/// Encodes a serialized control message into `scratch` with a control header.
pub fn packetize_control_into<'a>(payload: &[u8], scratch: &'a mut Vec<u8>) -> &'a [u8] {
    let total_len = PACKET_HEADER_BYTES + payload.len();
    scratch.resize(total_len, 0);
    let header = PacketHeader {
        kind: KIND_CONTROL,
        is_keyframe: false,
        frame_id: 0,
        timestamp_us: 0,
        chunk_idx: 0,
        total_chunks: 1,
    };
    header.write_to(&mut scratch[..PACKET_HEADER_BYTES]);
    scratch[PACKET_HEADER_BYTES..total_len].copy_from_slice(payload);
    &scratch[..total_len]
}
