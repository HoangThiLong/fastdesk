use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use fastdesk_core::{
    clear_recent_logs, log_revision, process_working_set_mb, recent_logs_text, SessionMetrics,
    SessionState,
};
use slint::{
    ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode, VecModel,
};

slint::include_modules!();

/// Wires the built-in Log Console Drawer toggle, copy, clear, and live 400ms refresh timer.
/// Caller must keep the returned `Timer` alive for the lifetime of `window.run()`.
pub fn wire_log_drawer(window: &MainWindow) -> Timer {
    let last_rev = Arc::new(AtomicU64::new(u64::MAX));

    let weak_toggle = window.as_weak();
    let rev_toggle = Arc::clone(&last_rev);
    window.on_toggle_logs_requested(move || {
        if let Some(win) = weak_toggle.upgrade() {
            let next = !win.get_logs_visible();
            win.set_logs_visible(next);
            if next {
                let rev = log_revision();
                rev_toggle.store(rev, Ordering::Relaxed);
                win.set_log_text(recent_logs_text().into());
            }
        }
    });

    window.on_copy_logs_requested(move || {
        let text = recent_logs_text();
        let _ = copy_to_clipboard(&text);
    });

    let weak_clear = window.as_weak();
    let rev_clear = Arc::clone(&last_rev);
    window.on_clear_logs_requested(move || {
        clear_recent_logs();
        rev_clear.store(log_revision(), Ordering::Relaxed);
        if let Some(win) = weak_clear.upgrade() {
            win.set_log_text("".into());
        }
    });

    let timer = Timer::default();
    let weak_poll = window.as_weak();
    let rev_poll = Arc::clone(&last_rev);
    timer.start(TimerMode::Repeated, Duration::from_millis(400), move || {
        let Some(win) = weak_poll.upgrade() else {
            return;
        };
        if !win.get_logs_visible() {
            return;
        }
        let rev = log_revision();
        if rev != rev_poll.swap(rev, Ordering::Relaxed) {
            win.set_log_text(recent_logs_text().into());
        }
    });
    timer
}

/// Updates the Client view's trusted hosts list model.
pub fn set_trusted_hosts_model(window: &MainWindow, rows: Vec<TrustedDeviceRow>) {
    window.set_trusted_devices(ModelRc::new(VecModel::from(rows)));
}

/// Updates the Host view's trusted clients list model.
pub fn set_host_trusted_clients_model(window: &MainWindow, rows: Vec<TrustedDeviceRow>) {
    window.set_host_trusted_clients(ModelRc::new(VecModel::from(rows)));
}

/// Supported WebRTC target bitrates (kbps) exposed in the UI selector (up to 20 Mbps for 1080p60).
pub const BITRATE_PRESETS_KBPS: [u32; 6] = [1500, 3000, 5000, 8000, 12000, 20000];
pub const DEFAULT_BITRATE_INDEX: usize = 1;

/// Maps a UI bitrate selector index to kbps (defaults to 3000 kbps).
pub fn bitrate_kbps_from_index(index: i32) -> u32 {
    BITRATE_PRESETS_KBPS
        .get(index.max(0) as usize)
        .copied()
        .unwrap_or(BITRATE_PRESETS_KBPS[DEFAULT_BITRATE_INDEX])
}

/// Maps a target bitrate in kbps to the nearest UI selector index.
pub fn index_from_bitrate_kbps(kbps: u32) -> i32 {
    let mut best_idx = DEFAULT_BITRATE_INDEX;
    let mut best_diff = u32::MAX;
    for (idx, &preset) in BITRATE_PRESETS_KBPS.iter().enumerate() {
        let diff = preset.abs_diff(kbps);
        if diff < best_diff {
            best_diff = diff;
            best_idx = idx;
        }
    }
    best_idx as i32
}

/// Formats an error message with the required `"Lỗi: ..."` prefix without duplicating it.
pub fn format_ui_error(reason: &str) -> String {
    let trimmed = reason.trim();
    if trimmed.starts_with("Lỗi:") {
        trimmed.to_string()
    } else {
        format!("Lỗi: {trimmed}")
    }
}

/// Copies UTF-8/ASCII text to the Windows clipboard without spawning a visible console window.
#[cfg(windows)]
pub fn copy_to_clipboard(text: &str) -> Result<(), String> {
    use std::io::Write;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut child = Command::new("clip")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("Failed to launch clip.exe: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(text.as_bytes())
            .map_err(|e| format!("Failed writing clipboard: {e}"))?;
    }
    let status = child
        .wait()
        .map_err(|e| format!("clip.exe wait failed: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err("clip.exe exited with non-zero status".into())
    }
}

#[cfg(not(windows))]
pub fn copy_to_clipboard(_text: &str) -> Result<(), String> {
    Err("Clipboard copy is only supported on Windows".into())
}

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

    /// Returns the current video frame dimensions `(width, height)`.
    pub fn dimensions(&self) -> (u32, u32) {
        (self.buffer.width(), self.buffer.height())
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

/// Applies a `SessionState` update onto the Slint `MainWindow` (Client/Stream flow).
pub fn apply_session_state(window: &MainWindow, state: &SessionState) {
    match state {
        SessionState::Idle | SessionState::Disconnected => {
            window.set_status_code("idle".into());
            window.set_status_label("Chưa kết nối".into());
            window.set_is_connecting(false);
            if window.get_active_page() == "stream" {
                window.set_active_page("client".into());
            }
            window.set_has_frame(false);
            window.set_fps(0);
            window.set_latency_ms(0);
            window.set_metrics_fps(0);
            window.set_metrics_bitrate_kbps(0);
            window.set_metrics_rtt_ms(0);
            window.set_metrics_dropped(0);
            window.set_metrics_ram_text(format!("{:.1} MB", process_working_set_mb()).into());
            window.set_has_metrics_snapshot(false);
            window.set_file_transfer_visible(false);
            window.set_file_transfer_active(false);
            window.set_file_transfer_awaiting_confirm(false);
            window.set_file_transfer_progress(0.0);
            window.set_file_transfer_label("".into());
            window.set_uac_prompt_active(false);
        }
        SessionState::Connecting => {
            window.set_status_code("connecting".into());
            window.set_status_label("Đang kết nối...".into());
            window.set_is_connecting(true);
            window.set_error_message("".into());
        }
        SessionState::Connected => {
            window.set_status_code("connected".into());
            window.set_status_label("Đã kết nối".into());
            window.set_is_connecting(false);
            window.set_active_page("stream".into());
            window.set_error_message("".into());
            window.set_has_metrics_snapshot(false);
            window.set_metrics_ram_text(format!("{:.1} MB", process_working_set_mb()).into());
        }
        SessionState::Error(msg) => {
            let formatted = format_ui_error(msg);
            window.set_status_code("error".into());
            window.set_status_label(formatted.as_str().into());
            window.set_is_connecting(false);
            if window.get_active_page() == "stream" {
                window.set_active_page("client".into());
            }
            window.set_error_message(formatted.into());
            window.set_has_metrics_snapshot(false);
        }
    }
}

/// Updates the UI connection status and StreamView route label (`Direct P2P` / `Relay` / `LAN UDP`).
pub fn apply_connected_route(window: &MainWindow, status_label: &str, route_short: &str) {
    window.set_status_code("connected".into());
    window.set_status_label(status_label.into());
    window.set_route_label(route_short.into());
}

/// Updates the 30-second `session_metrics` readout in `StreamView`.
pub fn apply_session_metrics(window: &MainWindow, metrics: &SessionMetrics) {
    window.set_metrics_fps(metrics.fps as i32);
    window.set_metrics_bitrate_kbps(metrics.bitrate_kbps as i32);
    window.set_metrics_rtt_ms(metrics.rtt_ms as i32);
    window.set_metrics_dropped(metrics.dropped_frames as i32);
    window.set_metrics_ram_text(format!("{:.1} MB", metrics.ram_mb).into());
    window.set_has_metrics_snapshot(true);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_bitrate_presets_and_defaults_to_3000() {
        assert_eq!(bitrate_kbps_from_index(0), 1500);
        assert_eq!(bitrate_kbps_from_index(1), 3000);
        assert_eq!(bitrate_kbps_from_index(2), 5000);
        assert_eq!(bitrate_kbps_from_index(3), 8000);
        assert_eq!(bitrate_kbps_from_index(4), 12000);
        assert_eq!(bitrate_kbps_from_index(5), 20000);
        assert_eq!(bitrate_kbps_from_index(99), 3000);
        assert_eq!(bitrate_kbps_from_index(-1), 1500);

        assert_eq!(index_from_bitrate_kbps(1500), 0);
        assert_eq!(index_from_bitrate_kbps(3000), 1);
        assert_eq!(index_from_bitrate_kbps(5000), 2);
        assert_eq!(index_from_bitrate_kbps(8000), 3);
        assert_eq!(index_from_bitrate_kbps(12000), 4);
        assert_eq!(index_from_bitrate_kbps(20000), 5);
    }

    #[test]
    fn formats_ui_error_prefix_idempotently() {
        assert_eq!(format_ui_error("HTTP 403"), "Lỗi: HTTP 403");
        assert_eq!(format_ui_error("Lỗi: timeout"), "Lỗi: timeout");
    }
}
