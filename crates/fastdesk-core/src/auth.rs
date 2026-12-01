use std::fmt;
use std::time::{Duration, Instant};

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::RngExt;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::CoreError;

/// Default pairing code time-to-live (120 seconds).
pub const PAIRING_TTL: Duration = Duration::from_secs(120);

/// Maximum failed pairing verification attempts allowed before locking.
pub const PAIRING_MAX_ATTEMPTS: u8 = 5;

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
}
