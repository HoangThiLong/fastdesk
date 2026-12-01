pub mod dxgi;
pub mod scaler;

use thiserror::Error;

pub use dxgi::DxgiCapturer;

/// Errors emitted by the Windows screen capture subsystem.
#[derive(Debug, Error)]
pub enum CaptureError {
    #[error("screen capture is not initialized: {0}")]
    NotInitialized(String),
    #[error("DXGI access lost and needs re-initialization")]
    AccessLost,
    #[error("platform capture failure: {0}")]
    Platform(String),
}

/// Pixel layout of captured CPU-accessible frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Bgra8,
}

/// Reusable captured frame container to avoid per-frame allocations.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: PixelFormat,
    pub timestamp_us: u64,
    pub data: Vec<u8>,
}

/// Abstraction over platform screen capture backends (DXGI Desktop Duplication).
pub trait ScreenCapturer: Send {
    /// Captures the next desktop frame if updated within `timeout_ms`.
    fn capture_next(&mut self, timeout_ms: u32) -> Result<Option<&CapturedFrame>, CaptureError>;

    /// Returns the output dimensions `(width, height)` produced by this capturer.
    fn dimensions(&self) -> (u32, u32);
}
