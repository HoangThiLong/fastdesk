pub mod auth;
pub mod config;
pub mod session;
pub mod trust_store;

use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use thiserror::Error;
use tracing_subscriber::EnvFilter;

pub use auth::{DeviceIdentity, PairingChallenge, PairingVerifyResult};
pub use config::{IceTransportPolicy, LocalRuntimeConfig, TurnConfig};
pub use session::{
    process_working_set_mb, HeartbeatTracker, LatestQueue, MetricsAggregator, SessionFsm,
    SessionMetrics,
};
pub use trust_store::{InMemoryTrustStore, KeyringTrustStore, TrustStore, TrustedDevice};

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

/// Initializes structured tracing with `RUST_LOG` fallback to `info`.
pub fn init_tracing(component: &str) {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,wgpu_core=warn,wgpu_hal=warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .try_init();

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
