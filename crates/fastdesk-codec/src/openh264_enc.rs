use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, FrameType};
use openh264::OpenH264API;

use crate::color::BgraToI420Buffer;
use crate::{CodecError, EncodedFrame, VideoConfig, VideoEncoder};

/// Software H.264 encoder backed by Cisco OpenH264 for Week 1 720p30.
pub struct OpenH264Encoder {
    config: VideoConfig,
    encoder: Encoder,
    yuv_buf: BgraToI420Buffer,
    frame_id: u64,
    force_next_keyframe: bool,
}

impl OpenH264Encoder {
    /// Creates a new `OpenH264Encoder` configured for `config.width x config.height`.
    pub fn new(config: VideoConfig) -> Result<Self, CodecError> {
        if config.width == 0
            || config.height == 0
            || !config.width.is_multiple_of(2)
            || !config.height.is_multiple_of(2)
        {
            return Err(CodecError::NotConfigured(
                "width and height must be non-zero even numbers".into(),
            ));
        }

        let enc_cfg = EncoderConfig::new()
            .bitrate(BitRate::from_bps(config.bitrate_bps))
            .max_frame_rate(FrameRate::from_hz(config.fps as f32))
            .skip_frames(false);

        let api = OpenH264API::from_source();
        let encoder = Encoder::with_api_config(api, enc_cfg)
            .map_err(|e| CodecError::Backend(format!("OpenH264 init failed: {e}")))?;

        Ok(Self {
            yuv_buf: BgraToI420Buffer::new(config.width as usize, config.height as usize),
            config,
            encoder,
            frame_id: 0,
            force_next_keyframe: true,
        })
    }
}

impl VideoEncoder for OpenH264Encoder {
    fn encode_bgra(
        &mut self,
        bgra: &[u8],
        stride: u32,
        timestamp_us: u64,
    ) -> Result<EncodedFrame, CodecError> {
        let min_len = stride as usize * self.config.height as usize;
        if bgra.len() < min_len {
            return Err(CodecError::InvalidDimensions {
                expected_w: self.config.width,
                expected_h: self.config.height,
                actual_w: stride / 4,
                actual_h: self.config.height,
            });
        }

        self.yuv_buf.convert_from_bgra(bgra, stride as usize);

        if self.force_next_keyframe {
            self.encoder.force_intra_frame();
            self.force_next_keyframe = false;
        }

        let bitstream = self
            .encoder
            .encode(&self.yuv_buf)
            .map_err(|e| CodecError::Backend(format!("OpenH264 encode failed: {e}")))?;

        let is_keyframe = matches!(bitstream.frame_type(), FrameType::IDR | FrameType::I);
        let data = bitstream.to_vec();
        let frame_id = self.frame_id;
        self.frame_id = self.frame_id.wrapping_add(1);

        Ok(EncodedFrame {
            frame_id,
            timestamp_us,
            is_keyframe,
            data,
        })
    }

    fn force_keyframe(&mut self) {
        self.force_next_keyframe = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_720p_synthetic_frames_with_keyframe() {
        let cfg = VideoConfig::default();
        let mut enc = OpenH264Encoder::new(cfg).expect("encoder init");
        let bgra = vec![96u8; (cfg.width * cfg.height * 4) as usize];

        let f0 = enc
            .encode_bgra(&bgra, cfg.width * 4, 0)
            .expect("first frame encode");
        assert!(f0.is_keyframe);
        assert!(!f0.data.is_empty());

        let f1 = enc
            .encode_bgra(&bgra, cfg.width * 4, 33_333)
            .expect("second frame encode");
        assert!(!f1.data.is_empty());

        enc.force_keyframe();
        let f2 = enc
            .encode_bgra(&bgra, cfg.width * 4, 66_666)
            .expect("forced keyframe encode");
        assert!(f2.is_keyframe);
    }
}
