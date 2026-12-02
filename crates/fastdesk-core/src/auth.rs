use std::fmt;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::RngExt;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::trust_store::TrustStore;
use crate::CoreError;

/// Default pairing code time-to-live (120 seconds).
pub const PAIRING_TTL: Duration = Duration::from_secs(120);

/// Maximum failed pairing verification attempts allowed before locking.
pub const PAIRING_MAX_ATTEMPTS: u8 = 5;

/// Allowed clock skew / freshness window for signed trusted-device auth tokens.
pub const TRUST_AUTH_WINDOW_SECS: u64 = 300;

/// Ed25519 device identity with zeroized private seed and redacted `Debug`.
pub struct DeviceIdentity {
    seed: Zeroizing<[u8; 32]>,
    signing_key: SigningKey,
}

impl fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceIdentity")
            .field("device_id", &self.device_id())
            .field("public_key_hex", &self.public_key_hex())
            .field("seed", &"[REDACTED]")
            .finish()
    }
}

impl DeviceIdentity {
    /// Generates a fresh random Ed25519 device identity.
    pub fn generate() -> Self {
        let mut raw = [0u8; 32];
        rand::rng().fill(&mut raw);
        Self::from_seed(raw)
    }

    /// Reconstructs a `DeviceIdentity` from a 32-byte private seed.
    pub fn from_seed(seed: [u8; 32]) -> Self {
        let z_seed = Zeroizing::new(seed);
        let signing_key = SigningKey::from_bytes(&z_seed);
        Self {
            seed: z_seed,
            signing_key,
        }
    }

    /// Returns the 32-byte private seed (used strictly for secure OS keystore persistence).
    pub fn seed_bytes(&self) -> &[u8; 32] {
        &self.seed
    }

    /// Returns the 32-byte Ed25519 public key encoded as lowercase hex.
    pub fn public_key_hex(&self) -> String {
        hex::encode(self.signing_key.verifying_key().to_bytes())
    }

    /// Returns a stable 32-char hex device identifier derived from SHA-256(pubkey).
    pub fn device_id(&self) -> String {
        let digest = Sha256::digest(self.signing_key.verifying_key().as_bytes());
        hex::encode(&digest[..16])
    }

    /// Returns a human-readable uppercase SHA-256 fingerprint (`XXXX-XXXX-XXXX-XXXX`).
    pub fn fingerprint(&self) -> String {
        format_sha256_fingerprint_bytes(self.signing_key.verifying_key().as_bytes())
    }

    /// Signs arbitrary bytes (such as a DTLS certificate fingerprint or pairing challenge).
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.signing_key.sign(message).to_bytes()
    }

    /// Verifies an Ed25519 signature using a hex-encoded public key.
    pub fn verify_hex(
        public_key_hex: &str,
        message: &[u8],
        signature_bytes: &[u8; 64],
    ) -> Result<(), CoreError> {
        let raw_pk = hex::decode(public_key_hex)
            .map_err(|e| CoreError::Config(format!("invalid pubkey hex: {e}")))?;
        let pk_arr: [u8; 32] = raw_pk
            .try_into()
            .map_err(|_| CoreError::Config("invalid pubkey length".into()))?;
        let verifying_key = VerifyingKey::from_bytes(&pk_arr)
            .map_err(|e| CoreError::Config(format!("invalid Ed25519 pubkey: {e}")))?;
        let sig = Signature::from_bytes(signature_bytes);
        verifying_key
            .verify(message, &sig)
            .map_err(|e| CoreError::Config(format!("signature verification failed: {e}")))
    }
}

/// Result of verifying a 6-digit pairing code on the Host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingVerifyResult {
    Accepted,
    InvalidCode { attempts_left: u8 },
    Expired,
    Locked,
}

/// Host-enforced 6-digit pairing challenge with 120s TTL and 5-attempt lockout.
pub struct PairingChallenge {
    code: Zeroizing<String>,
    created_at: Instant,
    ttl: Duration,
    failed_attempts: u8,
    max_attempts: u8,
    locked: bool,
}

impl fmt::Debug for PairingChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingChallenge")
            .field("code", &"[REDACTED]")
            .field("failed_attempts", &self.failed_attempts)
            .field("max_attempts", &self.max_attempts)
            .field("locked", &self.locked)
            .finish()
    }
}

impl PairingChallenge {
    /// Creates a new 6-digit pairing challenge valid for `PAIRING_TTL` (120s).
    pub fn generate(now: Instant) -> Self {
        let num: u32 = rand::rng().random_range(0..1_000_000);
        Self {
            code: Zeroizing::new(format!("{num:06}")),
            created_at: now,
            ttl: PAIRING_TTL,
            failed_attempts: 0,
            max_attempts: PAIRING_MAX_ATTEMPTS,
            locked: false,
        }
    }

    /// Returns the 6-digit pairing code solely for local display to the Host user.
    pub fn display_code(&self) -> &str {
        &self.code
    }

    /// Returns remaining seconds before expiration.
    pub fn remaining_secs(&self, now: Instant) -> u64 {
        let elapsed = now.saturating_duration_since(self.created_at);
        self.ttl.saturating_sub(elapsed).as_secs()
    }

    /// Verifies a candidate 6-digit code, enforcing lock and TTL on the Host side.
    pub fn verify(&mut self, candidate: &str, now: Instant) -> PairingVerifyResult {
        if self.locked {
            return PairingVerifyResult::Locked;
        }
        if now.saturating_duration_since(self.created_at) > self.ttl {
            self.locked = true;
            return PairingVerifyResult::Expired;
        }

        if constant_time_eq(self.code.as_bytes(), candidate.trim().as_bytes()) {
            self.locked = true; // Single-use once accepted
            return PairingVerifyResult::Accepted;
        }

        self.failed_attempts = self.failed_attempts.saturating_add(1);
        if self.failed_attempts >= self.max_attempts {
            self.locked = true;
            PairingVerifyResult::Locked
        } else {
            PairingVerifyResult::InvalidCode {
                attempts_left: self.max_attempts - self.failed_attempts,
            }
        }
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn format_sha256_fingerprint_bytes(pubkey_bytes: &[u8]) -> String {
    let digest = Sha256::digest(pubkey_bytes);
    let upper = hex::encode_upper(&digest[..8]);
    format!(
        "{}-{}-{}-{}",
        &upper[0..4],
        &upper[4..8],
        &upper[8..12],
        &upper[12..16]
    )
}

/// Returns current UTC Unix timestamp in seconds.
pub fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Validates a hex-encoded 32-byte Ed25519 public key and derives its canonical `device_id`.
pub fn derive_device_id_from_pubkey(public_key_hex: &str) -> Result<String, CoreError> {
    let raw_pk = hex::decode(public_key_hex.trim())
        .map_err(|e| CoreError::Config(format!("invalid pubkey hex: {e}")))?;
    let pk_arr: [u8; 32] = raw_pk
        .try_into()
        .map_err(|_| CoreError::Config("invalid pubkey length".into()))?;
    let verifying_key = VerifyingKey::from_bytes(&pk_arr)
        .map_err(|e| CoreError::Config(format!("invalid Ed25519 pubkey: {e}")))?;
    let digest = Sha256::digest(verifying_key.as_bytes());
    Ok(hex::encode(&digest[..16]))
}

/// Checks whether `device_id` equals the canonical SHA-256 identifier derived from `public_key_hex`.
pub fn verify_device_id_matches_pubkey(
    device_id: &str,
    public_key_hex: &str,
) -> Result<bool, CoreError> {
    let expected = derive_device_id_from_pubkey(public_key_hex)?;
    let candidate = device_id.trim().to_ascii_lowercase();
    Ok(constant_time_eq(expected.as_bytes(), candidate.as_bytes()))
}

/// Formats a human-readable uppercase SHA-256 fingerprint (`XXXX-XXXX-XXXX-XXXX`) from hex pubkey.
pub fn pubkey_fingerprint(public_key_hex: &str) -> Result<String, CoreError> {
    let raw_pk = hex::decode(public_key_hex.trim())
        .map_err(|e| CoreError::Config(format!("invalid pubkey hex: {e}")))?;
    let pk_arr: [u8; 32] = raw_pk
        .try_into()
        .map_err(|_| CoreError::Config("invalid pubkey length".into()))?;
    Ok(format_sha256_fingerprint_bytes(&pk_arr))
}

/// Builds a room-bound, timestamped, Ed25519-signed auth token for 1-tap trusted connection.
///
/// Format: `v1:<unix_secs>:<raw_token>:<ed25519_sig_hex>`.
pub fn build_trusted_auth_token(
    identity: &DeviceIdentity,
    room_id: &str,
    host_pubkey_hex: &str,
    raw_token: &str,
    unix_secs: u64,
) -> String {
    let msg = format!(
        "fastdesk-trust-v1:{}:{unix_secs}:{}:{}",
        room_id.trim(),
        host_pubkey_hex.trim().to_ascii_lowercase(),
        raw_token.trim()
    );
    let sig_hex = hex::encode(identity.sign(msg.as_bytes()));
    format!("v1:{unix_secs}:{}:{sig_hex}", raw_token.trim())
}

/// Verifies a signed trusted-device auth token against the Host's `TrustStore`.
///
/// Enforces:
/// 1. Fresh timestamp (`|now - ts| <= 300s`),
/// 2. `client_device_id` matches `SHA-256(client_pubkey_hex)[..16]`,
/// 3. `trust_store` holds an unrevoked entry matching BOTH `client_pubkey_hex` and `raw_token`,
/// 4. Ed25519 signature proves possession of `client_pubkey_hex`'s private key bound to `(room_id, host_pubkey_hex)`.
pub fn verify_trusted_auth_token(
    auth_token: &str,
    client_device_id: &str,
    client_pubkey_hex: &str,
    room_id: &str,
    host_pubkey_hex: &str,
    now_unix_secs: u64,
    trust_store: &dyn TrustStore,
) -> Result<bool, CoreError> {
    let mut parts = auth_token.trim().split(':');
    let Some("v1") = parts.next() else {
        return Ok(false);
    };
    let Some(ts_str) = parts.next() else {
        return Ok(false);
    };
    let Some(raw_token) = parts.next() else {
        return Ok(false);
    };
    let Some(sig_hex) = parts.next() else {
        return Ok(false);
    };
    if parts.next().is_some() || raw_token.is_empty() || sig_hex.len() != 128 {
        return Ok(false);
    }

    let Ok(ts) = ts_str.parse::<u64>() else {
        return Ok(false);
    };
    if now_unix_secs.abs_diff(ts) > TRUST_AUTH_WINDOW_SECS {
        return Ok(false);
    }

    if !verify_device_id_matches_pubkey(client_device_id, client_pubkey_hex).unwrap_or(false) {
        return Ok(false);
    }
    if !trust_store.verify_device_with_pubkey(client_device_id, client_pubkey_hex, raw_token)? {
        return Ok(false);
    }

    let Ok(raw_sig) = hex::decode(sig_hex) else {
        return Ok(false);
    };
    let Ok(sig_arr) = <[u8; 64]>::try_from(raw_sig.as_slice()) else {
        return Ok(false);
    };
    let expected_msg = format!(
        "fastdesk-trust-v1:{}:{ts}:{}:{raw_token}",
        room_id.trim(),
        host_pubkey_hex.trim().to_ascii_lowercase()
    );
    Ok(
        DeviceIdentity::verify_hex(client_pubkey_hex.trim(), expected_msg.as_bytes(), &sig_arr)
            .is_ok(),
    )
}

/// Builds a Host-signed probe response payload to prove authentic online status.
pub fn build_probe_response_payload(
    identity: &DeviceIdentity,
    nonce: &str,
    device_name: &str,
) -> String {
    let safe_nonce: String = nonce
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect();
    let safe_name: String = device_name
        .chars()
        .filter(|&c| c != ':' && c != '\r' && c != '\n')
        .take(64)
        .collect();
    let msg = format!("fastdesk-probe-v1:{safe_nonce}:{safe_name}");
    let sig_hex = hex::encode(identity.sign(msg.as_bytes()));
    format!("fastdesk-pong:{safe_nonce}:{sig_hex}:{safe_name}")
}

/// Verifies a Host-signed probe response payload against an expected nonce and trusted Host pubkey.
pub fn verify_probe_response_payload(
    payload: &str,
    expected_nonce: &str,
    expected_host_pubkey_hex: &str,
) -> Option<String> {
    let rest = payload.strip_prefix("fastdesk-pong:")?;
    let mut parts = rest.splitn(3, ':');
    let nonce = parts.next()?;
    let sig_hex = parts.next()?;
    let device_name = parts.next()?;
    if nonce != expected_nonce || sig_hex.len() != 128 {
        return None;
    }
    let raw_sig = hex::decode(sig_hex).ok()?;
    let sig_arr: [u8; 64] = raw_sig.try_into().ok()?;
    let msg = format!("fastdesk-probe-v1:{nonce}:{device_name}");
    DeviceIdentity::verify_hex(expected_host_pubkey_hex.trim(), msg.as_bytes(), &sig_arr).ok()?;
    Some(device_name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ed25519_sign_verify_and_redact_debug() {
        let id = DeviceIdentity::generate();
        let msg = b"sha-256 AB:CD:EF";
        let sig = id.sign(msg);
        DeviceIdentity::verify_hex(&id.public_key_hex(), msg, &sig).expect("valid signature");

        let mut bad_sig = sig;
        bad_sig[0] ^= 0xFF;
        assert!(DeviceIdentity::verify_hex(&id.public_key_hex(), msg, &bad_sig).is_err());

        let dbg = format!("{id:?}");
        assert!(dbg.contains("[REDACTED]"));
    }

    #[test]
    fn pairing_locks_after_five_wrong_attempts() {
        let t0 = Instant::now();
        let mut ch = PairingChallenge::generate(t0);
        let real = ch.display_code().to_string();
        assert_eq!(real.len(), 6);
        assert!(real.chars().all(|c| c.is_ascii_digit()));

        let wrong = if real == "000000" { "111111" } else { "000000" };
        for i in 1..=4 {
            assert_eq!(
                ch.verify(wrong, t0 + Duration::from_secs(1)),
                PairingVerifyResult::InvalidCode {
                    attempts_left: 5 - i
                }
            );
        }
        assert_eq!(
            ch.verify(wrong, t0 + Duration::from_secs(2)),
            PairingVerifyResult::Locked
        );
        // Even the real code must be rejected once locked
        assert_eq!(
            ch.verify(&real, t0 + Duration::from_secs(3)),
            PairingVerifyResult::Locked
        );
    }

    #[test]
    fn pairing_expires_after_120_seconds() {
        let t0 = Instant::now();
        let mut ch = PairingChallenge::generate(t0);
        let real = ch.display_code().to_string();
        assert_eq!(
            ch.verify(&real, t0 + Duration::from_secs(121)),
            PairingVerifyResult::Expired
        );
    }

    #[test]
    fn trusted_auth_token_prevents_spoofing_replay_and_wrong_room() {
        let mut store = crate::trust_store::InMemoryTrustStore::default();
        let host = DeviceIdentity::generate();
        let client = DeviceIdentity::generate();
        let impostor = DeviceIdentity::generate();

        let raw_token = store
            .issue_and_store_token(&client.device_id(), "My PC", &client.public_key_hex())
            .expect("issue");

        let now = 1_700_000_000u64;
        let auth = build_trusted_auth_token(
            &client,
            "fd-123456",
            &host.public_key_hex(),
            &raw_token,
            now,
        );

        // Happy path succeeds
        assert!(verify_trusted_auth_token(
            &auth,
            &client.device_id(),
            &client.public_key_hex(),
            "fd-123456",
            &host.public_key_hex(),
            now + 10,
            &store,
        )
        .expect("verify ok"));

        // Spoofed device_id mismatch rejected
        assert!(!verify_trusted_auth_token(
            &auth,
            &impostor.device_id(),
            &client.public_key_hex(),
            "fd-123456",
            &host.public_key_hex(),
            now + 10,
            &store,
        )
        .expect("spoofed id"));

        // Spoofed pubkey / signature by impostor rejected even if device_id claims client
        let spoof_auth = build_trusted_auth_token(
            &impostor,
            "fd-123456",
            &host.public_key_hex(),
            &raw_token,
            now,
        );
        assert!(!verify_trusted_auth_token(
            &spoof_auth,
            &client.device_id(),
            &client.public_key_hex(),
            "fd-123456",
            &host.public_key_hex(),
            now + 10,
            &store,
        )
        .expect("impostor sig"));

        // Cross-room replay rejected
        assert!(!verify_trusted_auth_token(
            &auth,
            &client.device_id(),
            &client.public_key_hex(),
            "fd-999999",
            &host.public_key_hex(),
            now + 10,
            &store,
        )
        .expect("wrong room"));

        // Stale timestamp (> 300s) rejected
        assert!(!verify_trusted_auth_token(
            &auth,
            &client.device_id(),
            &client.public_key_hex(),
            "fd-123456",
            &host.public_key_hex(),
            now + 301,
            &store,
        )
        .expect("stale token"));

        // Revoked device rejected
        store.revoke_device(&client.device_id()).expect("revoke");
        assert!(!verify_trusted_auth_token(
            &auth,
            &client.device_id(),
            &client.public_key_hex(),
            "fd-123456",
            &host.public_key_hex(),
            now + 10,
            &store,
        )
        .expect("revoked"));
    }

    #[test]
    fn signed_probe_response_verifies_host_identity() {
        let host = DeviceIdentity::generate();
        let impostor = DeviceIdentity::generate();
        let payload = build_probe_response_payload(&host, "nonce-42", "WORKSTATION");
        assert_eq!(
            verify_probe_response_payload(&payload, "nonce-42", &host.public_key_hex()),
            Some("WORKSTATION".to_string())
        );
        assert_eq!(
            verify_probe_response_payload(&payload, "wrong-nonce", &host.public_key_hex()),
            None
        );
        assert_eq!(
            verify_probe_response_payload(&payload, "nonce-42", &impostor.public_key_hex()),
            None
        );
    }
}
