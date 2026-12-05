pub mod audio;
pub mod auth;
pub mod config;
pub mod file_transfer;
pub mod session;
pub mod trust_store;
pub mod wol;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fmt;
use std::io::Write;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use thiserror::Error;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::{Context, Filter};
use tracing_subscriber::prelude::*;
use tracing_subscriber::EnvFilter;

pub use audio::{
    decode_adpcm_stereo_frame, encode_adpcm_stereo_frame, is_pcm_silent, AudioPlayerHandle,
    EncodedAudioChunk, WasapiAudioPlayer, WasapiLoopbackCapturer, AUDIO_CHANNELS,
    AUDIO_FRAME_SAMPLES, AUDIO_SAMPLE_RATE,
};

pub use auth::{
    build_probe_response_payload, build_trusted_auth_token, current_unix_secs,
    derive_device_id_from_pubkey, pubkey_fingerprint, verify_device_id_matches_pubkey,
    verify_probe_response_payload, verify_trusted_auth_token, DeviceIdentity, PairingChallenge,
    PairingVerifyResult, TRUST_AUTH_WINDOW_SECS,
};
pub use config::{IceTransportPolicy, LocalRuntimeConfig, TurnConfig};
pub use file_transfer::{
    compute_file_sha256, default_receive_dir, format_bytes_human, open_directory_in_explorer,
    pick_file_dialog, sanitize_file_name, unique_destination_path, FileReceiverSession,
    FileSenderSession, FILE_ACK_STRIDE_BYTES, FILE_CHUNK_SIZE, FILE_WINDOW_BYTES,
    LAN_FILE_ACK_STRIDE_BYTES, LAN_FILE_CHUNK_SIZE, MAX_TRANSFER_FILE_BYTES,
};
pub use session::{
    process_working_set_mb, HeartbeatTracker, LatestQueue, MetricsAggregator, SessionFsm,
    SessionMetrics,
};
pub use trust_store::{
    load_or_create_persistent_identity, ClientTrustStore, InMemoryTrustStore, KeyringTrustStore,
    TrustStore, TrustedDevice, TrustedHost,
};
pub use wol::{
    build_magic_packet, detect_primary_mac_address, format_mac_address, parse_mac_address,
    parse_primary_mac_from_ipconfig_all, send_wol_magic_packet, send_wol_magic_packet_to,
};

/// Returns the local human-readable machine name (`COMPUTERNAME`/`HOSTNAME` fallback `"FastDesk-PC"`).
pub fn local_device_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "FastDesk-PC".to_string())
}

/// Top-level error type for FastDesk session orchestration and configuration.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("invalid address '{0}': {1}")]
    InvalidAddress(String, String),
    #[error("session state transition from {from:?} to {to:?} is not allowed")]
    InvalidTransition {
        from: SessionState,
        to: SessionState,
    },
    #[error("configuration error: {0}")]
    Config(String),
}

/// Lifecycle state of a FastDesk remote desktop session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum SessionState {
    #[default]
    Idle,
    Disconnected,
    Connecting,
    Connected,
    Error(String),
}

impl SessionState {
    /// Returns a stable display label for UI badges and logs.
    pub fn label(&self) -> &str {
        match self {
            Self::Idle => "Idle",
            Self::Disconnected => "Disconnected",
            Self::Connecting => "Connecting",
            Self::Connected => "Connected",
            Self::Error(_) => "Error",
        }
    }
}

/// Basic session configuration for the Week 1 LAN vertical slice.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub host_bind: SocketAddr,
    pub target_width: u32,
    pub target_height: u32,
    pub target_fps: u32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            host_bind: SocketAddr::from(([0, 0, 0, 0], 9000)),
            target_width: 1280,
            target_height: 720,
            target_fps: 30,
        }
    }
}

static OS_10051_COUNT: AtomicU64 = AtomicU64::new(0);
static TURN_CREATE_PERM_COUNT: AtomicU64 = AtomicU64::new(0);
static ATTR_NOT_FOUND_COUNT: AtomicU64 = AtomicU64::new(0);

/// Resets per-session ICE/TURN noisy warning counters.
pub fn reset_ice_noise_counters() {
    OS_10051_COUNT.store(0, Ordering::Relaxed);
    TURN_CREATE_PERM_COUNT.store(0, Ordering::Relaxed);
    ATTR_NOT_FOUND_COUNT.store(0, Ordering::Relaxed);
}

/// Emits at most one `WARN` per error category for the current session with its occurrence count.
pub fn flush_ice_noise_warnings(session_id: &str) {
    let os_10051 = OS_10051_COUNT.swap(0, Ordering::Relaxed);
    if os_10051 > 0 {
        tracing::warn!(
            session_id,
            event = "ice_noise_summary",
            kind = "os_error_10051",
            occurrences = os_10051,
            "Suppressed repeated os error 10051 (network unreachable) to debug"
        );
    }
    let turn_perm = TURN_CREATE_PERM_COUNT.swap(0, Ordering::Relaxed);
    if turn_perm > 0 {
        tracing::warn!(
            session_id,
            event = "ice_noise_summary",
            kind = "turn_create_permission_failed",
            occurrences = turn_perm,
            "Suppressed repeated TURN CreatePermission failed warnings to debug"
        );
    }
    let attr_not_found = ATTR_NOT_FOUND_COUNT.swap(0, Ordering::Relaxed);
    if attr_not_found > 0 {
        tracing::warn!(
            session_id,
            event = "ice_noise_summary",
            kind = "stun_attribute_not_found",
            occurrences = attr_not_found,
            "Suppressed repeated STUN/ICE attribute-not-found warnings to debug"
        );
    }
}

#[derive(Default)]
struct NoiseMessageVisitor {
    is_os_10051: bool,
    is_turn_create_perm: bool,
    is_attr_not_found: bool,
}

impl NoiseMessageVisitor {
    fn inspect_str(&mut self, s: &str) {
        if s.contains("os error 10051") || s.contains("10051") && s.contains("unreachable") {
            self.is_os_10051 = true;
        }
        if s.contains("CreatePermission")
            && (s.contains("failed") || s.contains("Error") || s.contains("error"))
        {
            self.is_turn_create_perm = true;
        }
        if (s.contains("discard message from") && s.contains("attribute not found"))
            || (s.contains("IceHandler.handle_read") && s.contains("attribute not found"))
        {
            self.is_attr_not_found = true;
        }
    }
}

impl Visit for NoiseMessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            let formatted = format!("{value:?}");
            self.inspect_str(&formatted);
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" || field.name() == "error" {
            self.inspect_str(value);
        }
    }
}

struct IceNoiseFilter {
    env_filter: EnvFilter,
}

impl<S: Subscriber> Filter<S> for IceNoiseFilter {
    fn enabled(&self, meta: &tracing::Metadata<'_>, cx: &Context<'_, S>) -> bool {
        <EnvFilter as Filter<S>>::enabled(&self.env_filter, meta, cx)
    }

    fn event_enabled(&self, event: &Event<'_>, cx: &Context<'_, S>) -> bool {
        let meta = event.metadata();
        if meta.target() != "fastdesk_ice_noise"
            && (*meta.level() == Level::WARN || *meta.level() == Level::ERROR)
        {
            let mut visitor = NoiseMessageVisitor::default();
            event.record(&mut visitor);
            if visitor.is_os_10051 {
                OS_10051_COUNT.fetch_add(1, Ordering::Relaxed);
                tracing::debug!(
                    target: "fastdesk_ice_noise",
                    source_target = meta.target(),
                    "os error 10051 (demoted to debug)"
                );
                return false;
            }
            if visitor.is_turn_create_perm {
                TURN_CREATE_PERM_COUNT.fetch_add(1, Ordering::Relaxed);
                tracing::debug!(
                    target: "fastdesk_ice_noise",
                    source_target = meta.target(),
                    "TURN CreatePermission failed (demoted to debug)"
                );
                return false;
            }
            if visitor.is_attr_not_found {
                ATTR_NOT_FOUND_COUNT.fetch_add(1, Ordering::Relaxed);
                tracing::debug!(
                    target: "fastdesk_ice_noise",
                    source_target = meta.target(),
                    "STUN/ICE attribute not found (demoted to debug)"
                );
                return false;
            }
        }
        <EnvFilter as Filter<S>>::event_enabled(&self.env_filter, event, cx)
    }
}

/// Video resolution + framerate presets exposed in Host and Client Gaming controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoModePreset {
    #[default]
    Hd720p30,
    Hd720p60,
    Fhd1080p30,
    Fhd1080p60,
}

impl VideoModePreset {
    pub fn from_index(idx: i32) -> Self {
        match idx {
            0 => Self::Hd720p30,
            1 => Self::Hd720p60,
            2 => Self::Fhd1080p30,
            3 => Self::Fhd1080p60,
            _ => Self::Fhd1080p60,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::Hd720p30 => 0,
            Self::Hd720p60 => 1,
            Self::Fhd1080p30 => 2,
            Self::Fhd1080p60 => 3,
        }
    }

    pub fn dimensions_fps(self) -> (u32, u32, u32) {
        match self {
            Self::Hd720p30 => (1280, 720, 30),
            Self::Hd720p60 => (1280, 720, 60),
            Self::Fhd1080p30 => (1920, 1080, 30),
            Self::Fhd1080p60 => (1920, 1080, 60),
        }
    }

    pub fn recommended_bitrate_kbps(self) -> u32 {
        match self {
            Self::Hd720p30 => 3000,
            Self::Hd720p60 => 5000,
            Self::Fhd1080p30 => 8000,
            Self::Fhd1080p60 => 12000,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Hd720p30 => "720p · 30 FPS",
            Self::Hd720p60 => "720p · 60 FPS",
            Self::Fhd1080p30 => "1080p · 30 FPS",
            Self::Fhd1080p60 => "1080p · 60 FPS (Game)",
        }
    }
}

/// Attaches stdout/stderr to the parent terminal when launched from CLI, while keeping
/// double-clicked GUI launches completely free of any PowerShell/console window.
pub fn attach_parent_console_if_present() {
    #[cfg(windows)]
    unsafe {
        const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
        let _ = windows::Win32::System::Console::AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

const MAX_UI_LOG_LINES: usize = 300;
static UI_LOG_REVISION: AtomicU64 = AtomicU64::new(0);
static UI_LOG_LINES: OnceLock<Mutex<VecDeque<String>>> = OnceLock::new();

fn ui_log_ring() -> &'static Mutex<VecDeque<String>> {
    UI_LOG_LINES.get_or_init(|| Mutex::new(VecDeque::with_capacity(MAX_UI_LOG_LINES)))
}

/// Monotonic revision bumped whenever a new log line is recorded for the in-app log panel.
pub fn log_revision() -> u64 {
    UI_LOG_REVISION.load(Ordering::Relaxed)
}

/// Snapshot of recent in-app log lines joined by `\n`.
pub fn recent_logs_text() -> String {
    let guard = ui_log_ring().lock();
    let mut out = String::with_capacity(guard.len() * 80);
    for (i, line) in guard.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(line);
    }
    out
}

/// Clears the in-app log ring buffer.
pub fn clear_recent_logs() {
    ui_log_ring().lock().clear();
    UI_LOG_REVISION.fetch_add(1, Ordering::Relaxed);
}

#[derive(Clone, Copy)]
struct TeeUiLogMakeWriter;

struct TeeUiLogWriter {
    buf: Vec<u8>,
}

impl<'a> MakeWriter<'a> for TeeUiLogMakeWriter {
    type Writer = TeeUiLogWriter;

    fn make_writer(&'a self) -> Self::Writer {
        TeeUiLogWriter {
            buf: Vec::with_capacity(256),
        }
    }
}

impl Write for TeeUiLogWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let _ = std::io::stderr().write_all(data);
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let _ = std::io::stderr().flush();
        Ok(())
    }
}

impl Drop for TeeUiLogWriter {
    fn drop(&mut self) {
        if self.buf.is_empty() {
            return;
        }
        let text = String::from_utf8_lossy(&self.buf);
        let mut guard = ui_log_ring().lock();
        let mut pushed = false;
        for raw in text.lines() {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if guard.len() >= MAX_UI_LOG_LINES {
                guard.pop_front();
            }
            guard.push_back(trimmed.to_string());
            pushed = true;
        }
        if pushed {
            UI_LOG_REVISION.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Initializes structured tracing with `RUST_LOG` fallback to `info` and feeds the in-app log viewer.
pub fn init_tracing(component: &str) {
    attach_parent_console_if_present();
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,wgpu_core=warn,wgpu_hal=warn"));
    let fmt_layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_target(false)
        .with_writer(TeeUiLogMakeWriter)
        .with_filter(IceNoiseFilter { env_filter });
    let _ = tracing_subscriber::registry().with(fmt_layer).try_init();

    tracing::info!(
        session_id = "none",
        event = "tracing_initialized",
        component,
        "FastDesk logging initialized"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_matches_week1_target() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.target_width, 1280);
        assert_eq!(cfg.target_height, 720);
        assert_eq!(cfg.target_fps, 30);
        assert_eq!(cfg.host_bind.port(), 9000);
    }

    #[test]
    fn session_state_labels() {
        assert_eq!(SessionState::Idle.label(), "Idle");
        assert_eq!(SessionState::Disconnected.label(), "Disconnected");
        assert_eq!(SessionState::Connecting.label(), "Connecting");
        assert_eq!(SessionState::Connected.label(), "Connected");
        assert_eq!(SessionState::Error("timeout".into()).label(), "Error");
    }
}
