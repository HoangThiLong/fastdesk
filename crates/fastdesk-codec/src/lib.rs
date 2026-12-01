pub mod color;
pub mod openh264_dec;
pub mod openh264_enc;

use thiserror::Error;

pub use openh264_dec::OpenH264Decoder;
pub use openh264_enc::OpenH264Encoder;

/// Errors emitted by video encoders and decoders.
#[derive(Debug, Error)]
pub enum CodecError {
    #[error("codec not configured: {0}")]
    NotConfigured(String),
    #[error(
        "invalid frame dimensions: expected {expected_w}x{expected_h}, got {actual_w}x{actual_h}"
    )]
    InvalidDimensions {
        expected_w: u32,
        expected_h: u32,
        actual_w: u32,
        actual_h: u32,
    },
    #[error("codec backend failure: {0}")]
    Backend(String),
}

/// Video stream configuration shared between encoder and decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
}

impl Default for VideoConfig {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            fps: 30,
            bitrate_bps: 3_000_000,
        }
    }
}

/// Encoded H.264/HEVC frame payload.
#[derive(Debug, Clone)]
pub struct EncodedFrame {
    pub frame_id: u64,
    pub timestamp_us: u64,
    pub is_keyframe: bool,
    pub data: Vec<u8>,
}

/// Decoded RGBA frame ready for UI presentation.
#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub timestamp_us: u64,
    pub rgba: Vec<u8>,
}

/// Trait implemented by software (OpenH264) and hardware (MFT/NVENC/AMF/QSV) encoders.
pub trait VideoEncoder: Send {
    fn encode_bgra(
        &mut self,
        bgra: &[u8],
        stride: u32,
        timestamp_us: u64,
    ) -> Result<EncodedFrame, CodecError>;

    fn force_keyframe(&mut self);
}

/// Trait implemented by software and hardware video decoders.
pub trait VideoDecoder: Send {
    fn decode_into(
        &mut self,
        bitstream: &[u8],
        timestamp_us: u64,
        out: &mut DecodedFrame,
    ) -> Result<bool, CodecError>;
}
