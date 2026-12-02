use std::fmt;
use std::path::Path;

use serde::Deserialize;
use zeroize::{Zeroize, Zeroizing};

use crate::CoreError;

const DEFAULT_STUN_URL: &str = "stun:stun.l.google.com:19302";

/// ICE candidate transport policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IceTransportPolicy {
    #[default]
    All,
    Relay,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RawSignalingConfig {
    #[serde(default)]
    url: String,
}

#[derive(Debug, Clone, Deserialize)]
struct RawIceConfig {
    #[serde(default = "default_stun_urls")]
    stun_urls: Vec<String>,
    #[serde(default)]
    transport_policy: IceTransportPolicy,
}

impl Default for RawIceConfig {
    fn default() -> Self {
        Self {
            stun_urls: default_stun_urls(),
            transport_policy: IceTransportPolicy::All,
        }
    }
}

#[derive(Clone, Default, Deserialize)]
struct RawTurnConfig {
    #[serde(default)]
    urls: Vec<String>,
    #[serde(default)]
    username: String,
    #[serde(default)]
    credential: String,
}

impl Drop for RawTurnConfig {
    fn drop(&mut self) {
        self.username.zeroize();
        self.credential.zeroize();
    }
}

#[derive(Default, Deserialize)]
struct RawLocalConfig {
    #[serde(default)]
    signaling: RawSignalingConfig,
    #[serde(default)]
    ice: RawIceConfig,
    #[serde(default)]
    turn: RawTurnConfig,
}

fn default_stun_urls() -> Vec<String> {
    vec![DEFAULT_STUN_URL.to_string()]
}

/// TURN server configuration with zeroized secret credential and redacted `Debug`.
#[derive(Clone, Default)]
pub struct TurnConfig {
    pub urls: Vec<String>,
    pub username: String,
    pub credential: Zeroizing<String>,
}

impl fmt::Debug for TurnConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TurnConfig")
            .field("urls", &self.urls)
            .field("username_set", &!self.username.is_empty())
            .field(
                "credential",
                if self.credential.is_empty() {
                    &""
                } else {
                    &"[REDACTED]"
                },
            )
            .finish()
    }
}

/// Runtime network/ICE/TURN configuration loaded from env vars and `config.local.toml`.
#[derive(Debug, Clone)]
pub struct LocalRuntimeConfig {
    pub signaling_url: String,
    pub stun_urls: Vec<String>,
    pub ice_transport_policy: IceTransportPolicy,
    pub turn: TurnConfig,
}

impl Default for LocalRuntimeConfig {
    fn default() -> Self {
        Self {
            signaling_url: String::new(),
            stun_urls: default_stun_urls(),
            ice_transport_policy: IceTransportPolicy::All,
            turn: TurnConfig::default(),
        }
    }
}

impl LocalRuntimeConfig {
    /// Loads configuration from `config_path` (default `config.local.toml` if omitted),
    /// then applies environment variable overrides without ever logging secrets.
    pub fn load(config_path: Option<&Path>) -> Result<Self, CoreError> {
        let path = config_path.unwrap_or_else(|| Path::new("config.local.toml"));
        let mut cfg = match std::fs::read_to_string(path) {
            Ok(content) => Self::from_toml_str(&content)?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(err) => {
                return Err(CoreError::Config(format!(
                    "failed to read {}: {err}",
                    path.display()
                )));
            }
        };

        cfg.apply_env_overrides()?;
        Ok(cfg)
    }

    /// Parses configuration from a TOML string.
    pub fn from_toml_str(toml_str: &str) -> Result<Self, CoreError> {
        let raw: RawLocalConfig = toml::from_str(toml_str)
            .map_err(|e| CoreError::Config(format!("invalid TOML config: {e}")))?;

        let stun_urls = if raw.ice.stun_urls.is_empty() {
            default_stun_urls()
        } else {
            raw.ice.stun_urls
        };

        Ok(Self {
            signaling_url: raw.signaling.url,
            stun_urls,
            ice_transport_policy: raw.ice.transport_policy,
            turn: TurnConfig {
                urls: raw.turn.urls.clone(),
                username: raw.turn.username.clone(),
                credential: Zeroizing::new(raw.turn.credential.clone()),
            },
        })
    }

    /// Removes all configured TURN servers/credentials (`--stun-only` diagnostic mode).
    pub fn disable_turn(&mut self) {
        self.turn.urls.clear();
        self.turn.username.zeroize();
        self.turn.username.clear();
        self.turn.credential = Zeroizing::new(String::new());
    }

    fn apply_env_overrides(&mut self) -> Result<(), CoreError> {
        if let Ok(val) = std::env::var("FASTDESK_SIGNALING_URL") {
            self.signaling_url = val;
        }
        if let Ok(val) = std::env::var("FASTDESK_TURN_URL") {
            if !val.trim().is_empty() {
                self.turn.urls = val
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
        }
        if let Ok(val) = std::env::var("FASTDESK_TURN_USERNAME") {
            self.turn.username = val;
        }
        if let Ok(val) = std::env::var("FASTDESK_TURN_CREDENTIAL") {
            self.turn.credential = Zeroizing::new(val);
        }
        if let Ok(val) = std::env::var("FASTDESK_ICE_POLICY") {
            self.ice_transport_policy = match val.trim().to_ascii_lowercase().as_str() {
                "all" => IceTransportPolicy::All,
                "relay" => IceTransportPolicy::Relay,
                other => {
                    return Err(CoreError::Config(format!(
                        "invalid FASTDESK_ICE_POLICY '{other}', expected 'all' or 'relay'"
                    )));
                }
            };
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_toml_and_redacts_turn_secret_in_debug() {
        let toml_text = r#"
[signaling]
url = "wss://example.workers.dev/ws"

[ice]
stun_urls = ["stun:stun.l.google.com:19302"]
transport_policy = "relay"

[turn]
urls = ["turn:openrelay.metered.ca:80"]
username = "demo-user"
credential = "super-secret-value"
"#;

        let cfg = LocalRuntimeConfig::from_toml_str(toml_text).expect("valid toml");
        assert_eq!(cfg.signaling_url, "wss://example.workers.dev/ws");
        assert_eq!(cfg.ice_transport_policy, IceTransportPolicy::Relay);
        assert_eq!(cfg.turn.urls, vec!["turn:openrelay.metered.ca:80"]);
        assert_eq!(cfg.turn.username, "demo-user");
        assert_eq!(cfg.turn.credential.as_str(), "super-secret-value");

        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("super-secret-value"));
        assert!(dbg.contains("[REDACTED]"));
    }
}
