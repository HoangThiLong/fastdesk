use crate::packetizer::{PacketHeader, MAX_VIDEO_CHUNK_BYTES};

/// Result produced when feeding a video chunk into `FrameReassembler`.
#[derive(Debug, PartialEq, Eq)]
pub enum ReassembleStatus<'a> {
    /// Chunk accepted; frame is still waiting for remaining chunks.
    Pending,
    /// Stale or duplicate chunk ignored without requesting a keyframe.
    Ignored,
    /// Older incomplete frame was dropped because a newer frame arrived; request keyframe.
    DroppedAskKeyframe,
    /// Complete frame reassembled and ready for decoding.
    Complete {
        frame_id: u64,
        timestamp_us: u64,
        is_keyframe: bool,
        data: &'a [u8],
    },
}

/// Reassembles UDP video chunks into complete H.264 frames while dropping stale/incomplete frames.
pub struct FrameReassembler {
    current_frame_id: Option<u64>,
    last_completed_frame_id: Option<u64>,
    timestamp_us: u64,
    is_keyframe: bool,
    total_chunks: usize,
    received_count: usize,
    last_chunk_len: usize,
    received_flags: Vec<bool>,
    buffer: Vec<u8>,
}

impl Default for FrameReassembler {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameReassembler {
    /// Pre-allocates reassembly storage for 720p30 frames.
    pub fn new() -> Self {
        Self {
            current_frame_id: None,
            last_completed_frame_id: None,
            timestamp_us: 0,
            is_keyframe: false,
            total_chunks: 0,
            received_count: 0,
            last_chunk_len: 0,
            received_flags: Vec::with_capacity(128),
            buffer: Vec::with_capacity(256 * 1024),
        }
    }

    /// Feeds one video chunk datagram payload (without the 24-byte header).
    pub fn push_chunk(&mut self, header: PacketHeader, payload: &[u8]) -> ReassembleStatus<'_> {
        let total = header.total_chunks as usize;
        let idx = header.chunk_idx as usize;
        if total == 0 || idx >= total || payload.len() > MAX_VIDEO_CHUNK_BYTES {
            return ReassembleStatus::Ignored;
        }

        if let Some(done_id) = self.last_completed_frame_id {
            if header.frame_id <= done_id {
                return ReassembleStatus::Ignored;
            }
        }

        let mut dropped_prev = false;
        match self.current_frame_id {
            Some(cur_id) if header.frame_id < cur_id => {
                return ReassembleStatus::Ignored;
            }
            Some(cur_id) if header.frame_id > cur_id => {
                // Incomplete previous frame is discarded immediately to prevent latency buildup.
                dropped_prev = true;
                self.reset_for_frame(header);
            }
            None => {
                if let Some(done_id) = self.last_completed_frame_id {
                    if header.frame_id > done_id + 1 {
                        dropped_prev = true;
                    }
                }
                self.reset_for_frame(header);
            }
            Some(_) => {
                if total != self.total_chunks {
                    return ReassembleStatus::Ignored;
                }
            }
        }

        if self.received_flags[idx] {
            return if dropped_prev {
                ReassembleStatus::DroppedAskKeyframe
            } else {
                ReassembleStatus::Ignored
            };
        }

        let offset = idx * MAX_VIDEO_CHUNK_BYTES;
        let needed = offset + payload.len();
        if self.buffer.len() < needed {
            self.buffer.resize(needed, 0);
        }
        self.buffer[offset..needed].copy_from_slice(payload);
        self.received_flags[idx] = true;
        self.received_count += 1;

        if idx + 1 == self.total_chunks {
            self.last_chunk_len = payload.len();
        }

        if self.received_count == self.total_chunks {
            let total_len = (self.total_chunks - 1) * MAX_VIDEO_CHUNK_BYTES + self.last_chunk_len;
            self.last_completed_frame_id = Some(header.frame_id);
            self.current_frame_id = None;
            return ReassembleStatus::Complete {
                frame_id: header.frame_id,
                timestamp_us: self.timestamp_us,
                is_keyframe: self.is_keyframe,
                data: &self.buffer[..total_len],
            };
        }

        if dropped_prev {
            ReassembleStatus::DroppedAskKeyframe
        } else {
            ReassembleStatus::Pending
        }
    }

    fn reset_for_frame(&mut self, header: PacketHeader) {
        let total = header.total_chunks as usize;
        self.current_frame_id = Some(header.frame_id);
        self.timestamp_us = header.timestamp_us;
        self.is_keyframe = header.is_keyframe;
        self.total_chunks = total;
        self.received_count = 0;
        self.last_chunk_len = 0;
        self.received_flags.clear();
        self.received_flags.resize(total, false);
        let max_size = total * MAX_VIDEO_CHUNK_BYTES;
        if self.buffer.capacity() < max_size {
            self.buffer.reserve(max_size - self.buffer.capacity());
        }
        self.buffer.resize(max_size, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packetizer::{packetize_video_frame, PACKET_HEADER_BYTES};

    fn collect_packets(frame_id: u64, keyframe: bool, payload: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut scratch = Vec::new();
        packetize_video_frame(
            frame_id,
            frame_id * 33_333,
            keyframe,
            payload,
            &mut scratch,
            |pkt| {
                out.push(pkt.to_vec());
            },
        );
        out
    }

    #[test]
    fn reassembles_in_order() {
        let payload: Vec<u8> = (0..3000).map(|i| (i % 251) as u8).collect();
        let pkts = collect_packets(1, true, &payload);
        assert_eq!(pkts.len(), 3);

        let mut reasm = FrameReassembler::new();
        for (i, pkt) in pkts.iter().enumerate() {
            let hdr = PacketHeader::parse(pkt).expect("valid header");
            let status = reasm.push_chunk(hdr, &pkt[PACKET_HEADER_BYTES..]);
            if i < pkts.len() - 1 {
                assert_eq!(status, ReassembleStatus::Pending);
            } else {
                assert_eq!(
                    status,
                    ReassembleStatus::Complete {
                        frame_id: 1,
                        timestamp_us: 33_333,
                        is_keyframe: true,
                        data: &payload,
                    }
                );
            }
        }
    }

    #[test]
    fn reassembles_out_of_order() {
        let payload: Vec<u8> = (0..2800).map(|i| (i % 199) as u8).collect();
        let pkts = collect_packets(2, false, &payload);
        assert_eq!(pkts.len(), 3);

        let mut reasm = FrameReassembler::new();
        for &idx in &[2usize, 0, 1] {
            let pkt = &pkts[idx];
            let hdr = PacketHeader::parse(pkt).expect("valid header");
            let status = reasm.push_chunk(hdr, &pkt[PACKET_HEADER_BYTES..]);
            if idx != 1 {
                assert_eq!(status, ReassembleStatus::Pending);
            } else {
                assert_eq!(
                    status,
                    ReassembleStatus::Complete {
                        frame_id: 2,
                        timestamp_us: 66_666,
                        is_keyframe: false,
                        data: &payload,
                    }
                );
            }
        }
    }

    #[test]
    fn drops_incomplete_frame_on_loss_and_requests_keyframe() {
        let p1 = vec![11u8; 2500];
        let p2 = vec![22u8; 2500];
        let pkts1 = collect_packets(10, false, &p1);
        let pkts2 = collect_packets(11, true, &p2);

        let mut reasm = FrameReassembler::new();
        // Receive only first chunk of frame 10 (simulate packet loss on chunk 1 & 2)
        let h1 = PacketHeader::parse(&pkts1[0]).expect("hdr");
        assert_eq!(
            reasm.push_chunk(h1, &pkts1[0][PACKET_HEADER_BYTES..]),
            ReassembleStatus::Pending
        );

        // Frame 11 arrives -> frame 10 must be dropped and keyframe requested
        let h2_0 = PacketHeader::parse(&pkts2[0]).expect("hdr");
        assert_eq!(
            reasm.push_chunk(h2_0, &pkts2[0][PACKET_HEADER_BYTES..]),
            ReassembleStatus::DroppedAskKeyframe
        );

        // Complete frame 11
        for pkt in &pkts2[1..] {
            let hdr = PacketHeader::parse(pkt).expect("hdr");
            let status = reasm.push_chunk(hdr, &pkt[PACKET_HEADER_BYTES..]);
            if let ReassembleStatus::Complete { frame_id, data, .. } = status {
                assert_eq!(frame_id, 11);
                assert_eq!(data, &p2[..]);
            }
        }

        // Late chunk from frame 10 must be ignored
        let h1_late = PacketHeader::parse(&pkts1[1]).expect("hdr");
        assert_eq!(
            reasm.push_chunk(h1_late, &pkts1[1][PACKET_HEADER_BYTES..]),
            ReassembleStatus::Ignored
        );
    }
}
