use fastdesk_core::SessionState;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

slint::include_modules!();

/// Helper for updating the Slint video preview surface from a decoded RGBA buffer.
pub struct VideoSurface {
    buffer: SharedPixelBuffer<Rgba8Pixel>,
}

impl VideoSurface {
    /// Pre-allocates a reusable RGBA pixel buffer for the given dimensions.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            buffer: SharedPixelBuffer::new(width, height),
        }
    }

    /// Copies RGBA bytes into the pre-allocated buffer and returns a Slint `Image`.
    pub fn update_rgba(&mut self, width: u32, height: u32, rgba: &[u8]) -> Option<Image> {
        if self.buffer.width() != width || self.buffer.height() != height {
            self.buffer = SharedPixelBuffer::new(width, height);
        }
        let dest = self.buffer.make_mut_bytes();
        if rgba.len() != dest.len() {
            return None;
        }
        dest.copy_from_slice(rgba);
        Some(Image::from_rgba8_premultiplied(self.buffer.clone()))
    }
}

/// Applies a `SessionState` update onto the Slint `MainWindow`.
pub fn apply_session_state(window: &MainWindow, state: &SessionState) {
    window.set_status_label(state.label().into());
    match state {
        SessionState::Idle | SessionState::Disconnected => {
            window.set_is_connecting(false);
            window.set_in_stream_view(false);
            window.set_has_frame(false);
            window.set_fps(0);
            window.set_latency_ms(0);
        }
        SessionState::Connecting => {
            window.set_is_connecting(true);
            window.set_error_message("".into());
        }
        SessionState::Connected => {
            window.set_is_connecting(false);
            window.set_in_stream_view(true);
            window.set_error_message("".into());
        }
        SessionState::Error(msg) => {
            window.set_is_connecting(false);
            window.set_in_stream_view(false);
            window.set_error_message(msg.as_str().into());
        }
    }
}
