use openh264::decoder::Decoder;
use openh264::formats::YUVSource;
use openh264::nal_units;

use crate::color::i420_to_rgba;
use crate::{CodecError, DecodedFrame, VideoDecoder};

/// Software H.264 decoder backed by Cisco OpenH264 for Week 1 720p30.
pub struct OpenH264Decoder {
    decoder: Decoder,
}

impl OpenH264Decoder {
    /// Creates a new `OpenH264Decoder` using default OpenH264 API.
    pub fn new() -> Result<Self, CodecError> {
        let decoder = Decoder::new()
            .map_err(|e| CodecError::Backend(format!("OpenH264 decoder init failed: {e}")))?;
        Ok(Self { decoder })
    }
}

impl VideoDecoder for OpenH264Decoder {
    fn decode_into(
        &mut self,
        bitstream: &[u8],
        timestamp_us: u64,
        out: &mut DecodedFrame,
    ) -> Result<bool, CodecError> {
        let mut produced = false;
        for nal in nal_units(bitstream) {
            match self.decoder.decode(nal) {
                Ok(Some(yuv)) => {
                    let (w, h) = yuv.dimensions();
                    out.width = w as u32;
                    out.height = h as u32;
                    out.timestamp_us = timestamp_us;
                    i420_to_rgba(&yuv, &mut out.rgba);
                    produced = true;
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::debug!(
                        session_id = "codec",
                        event = "decode_nal_warning",
                        error = %err,
                        "OpenH264 skipped/errored on NAL unit"
                    );
                }
            }
        }
        Ok(produced)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{OpenH264Encoder, VideoConfig, VideoEncoder};

    #[test]
    fn round_trip_encode_decode_720p_synthetic() {
        let cfg = VideoConfig::default();
        let mut enc = OpenH264Encoder::new(cfg).expect("encoder init");
        let mut dec = OpenH264Decoder::new().expect("decoder init");

        // Solid teal-ish BGRA test frame
        let mut bgra = vec![0u8; (cfg.width * cfg.height * 4) as usize];
        for px in bgra.chunks_exact_mut(4) {
            px[0] = 200; // B
            px[1] = 160; // G
            px[2] = 40; // R
            px[3] = 255; // A
        }

        let encoded = enc
            .encode_bgra(&bgra, cfg.width * 4, 1000)
            .expect("encode frame");
        assert!(encoded.is_keyframe);

        let mut decoded = DecodedFrame {
            width: 0,
            height: 0,
            timestamp_us: 0,
            rgba: Vec::with_capacity((cfg.width * cfg.height * 4) as usize),
        };
        let got_frame = dec
            .decode_into(&encoded.data, encoded.timestamp_us, &mut decoded)
            .expect("decode should succeed");

        assert!(got_frame);
        assert_eq!(decoded.width, 1280);
        assert_eq!(decoded.height, 720);
        assert_eq!(decoded.rgba.len(), 1280 * 720 * 4);
    }
}
