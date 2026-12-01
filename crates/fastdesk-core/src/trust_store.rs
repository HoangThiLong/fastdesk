use std::collections::HashMap;

use rand::RngExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::auth::DeviceIdentity;
use crate::CoreError;

const KEYRING_SERVICE: &str = "fastdesk";
const KEYRING_IDENTITY_USER: &str = "device-identity-seed";
const KEYRING_TRUSTED_USER: &str = "trusted-devices-toml";

#[derive(Serialize, Deserialize)]
struct TrustedDeviceList {
    #[serde(default)]
    devices: Vec<TrustedDevice>,
}

/// Metadata stored for a paired remote device (never stores plaintext tokens).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedDevice {
    pub device_id: String,
    pub name: String,
    pub pubkey_hex: String,
    pub token_hash_hex: String,
    pub revoked: bool,
}

/// Persistent trust store abstraction for device identity and paired device tokens.
pub trait TrustStore {
    fn load_or_create_identity(&self) -> Result<DeviceIdentity, CoreError>;
    fn issue_and_store_token(
        &mut self,
        device_id: &str,
        name: &str,
        pubkey_hex: &str,
    ) -> Result<Zeroizing<String>, CoreError>;
    fn verify_device(&self, device_id: &str, token: &str) -> Result<bool, CoreError>;
    fn revoke_device(&mut self, device_id: &str) -> Result<bool, CoreError>;
    fn list_devices(&self) -> Result<Vec<TrustedDevice>, CoreError>;
}

fn hash_token(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    hex::encode(digest)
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

fn generate_token() -> Zeroizing<String> {
    let mut bytes = [0u8; 32];
    rand::rng().fill(&mut bytes);
    let tok = Zeroizing::new(hex::encode(bytes));
    bytes.fill(0);
    tok
}

/// In-memory trust store for fast deterministic unit tests.
#[derive(Default)]
pub struct InMemoryTrustStore {
    identity_seed: Option<Zeroizing<[u8; 32]>>,
    devices: HashMap<String, TrustedDevice>,
}

impl TrustStore for InMemoryTrustStore {
    fn load_or_create_identity(&self) -> Result<DeviceIdentity, CoreError> {
        if let Some(seed) = &self.identity_seed {
            Ok(DeviceIdentity::from_seed(**seed))
        } else {
            Ok(DeviceIdentity::generate())
        }
    }

    fn issue_and_store_token(
        &mut self,
        device_id: &str,
        name: &str,
        pubkey_hex: &str,
    ) -> Result<Zeroizing<String>, CoreError> {
        let token = generate_token();
        let entry = TrustedDevice {
            device_id: device_id.to_string(),
            name: name.to_string(),
            pubkey_hex: pubkey_hex.to_string(),
            token_hash_hex: hash_token(&token),
            revoked: false,
        };
        self.devices.insert(device_id.to_string(), entry);
        Ok(token)
    }

    fn verify_device(&self, device_id: &str, token: &str) -> Result<bool, CoreError> {
        let Some(dev) = self.devices.get(device_id) else {
            return Ok(false);
        };
        if dev.revoked {
            return Ok(false);
        }
        let candidate_hash = Zeroizing::new(hash_token(token));
        Ok(constant_time_eq(
            dev.token_hash_hex.as_bytes(),
            candidate_hash.as_bytes(),
        ))
    }

    fn revoke_device(&mut self, device_id: &str) -> Result<bool, CoreError> {
        if let Some(dev) = self.devices.get_mut(device_id) {
            dev.revoked = true;
            return Ok(true);
        }
        Ok(false)
    }

    fn list_devices(&self) -> Result<Vec<TrustedDevice>, CoreError> {
        Ok(self.devices.values().cloned().collect())
    }
}

/// Windows Credential Manager-backed trust store via `keyring`.
pub struct KeyringTrustStore {
    service: String,
}

impl Default for KeyringTrustStore {
    fn default() -> Self {
        Self::new(KEYRING_SERVICE)
    }
}

impl KeyringTrustStore {
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }

    fn load_devices_map(&self) -> Result<HashMap<String, TrustedDevice>, CoreError> {
        let entry = keyring::Entry::new(&self.service, KEYRING_TRUSTED_USER)
            .map_err(|e| CoreError::Config(format!("keyring entry failed: {e}")))?;
        match entry.get_password() {
            Ok(raw_toml) => {
                let list: TrustedDeviceList = toml::from_str(&raw_toml)
                    .map_err(|e| CoreError::Config(format!("invalid trusted store toml: {e}")))?;
                Ok(list
                    .devices
                    .into_iter()
                    .map(|d| (d.device_id.clone(), d))
                    .collect())
            }
            Err(keyring::Error::NoEntry) => Ok(HashMap::new()),
            Err(err) => Err(CoreError::Config(format!("keyring read failed: {err}"))),
        }
    }

    fn save_devices_map(&self, map: &HashMap<String, TrustedDevice>) -> Result<(), CoreError> {
        let entry = keyring::Entry::new(&self.service, KEYRING_TRUSTED_USER)
            .map_err(|e| CoreError::Config(format!("keyring entry failed: {e}")))?;
        let payload = TrustedDeviceList {
            devices: map.values().cloned().collect(),
        };
        let raw_toml = toml::to_string(&payload)
            .map_err(|e| CoreError::Config(format!("serialize trusted store failed: {e}")))?;
        entry
            .set_password(&raw_toml)
            .map_err(|e| CoreError::Config(format!("keyring write failed: {e}")))
    }
}

impl TrustStore for KeyringTrustStore {
    fn load_or_create_identity(&self) -> Result<DeviceIdentity, CoreError> {
        let entry = keyring::Entry::new(&self.service, KEYRING_IDENTITY_USER)
            .map_err(|e| CoreError::Config(format!("keyring entry failed: {e}")))?;

        match entry.get_password() {
            Ok(seed_hex) => {
                let seed_hex = Zeroizing::new(seed_hex);
                let raw = Zeroizing::new(
                    hex::decode(seed_hex.as_str())
                        .map_err(|e| CoreError::Config(format!("invalid seed hex: {e}")))?,
                );
                let arr: [u8; 32] = raw
                    .as_slice()
                    .try_into()
                    .map_err(|_| CoreError::Config("invalid seed length".into()))?;
                Ok(DeviceIdentity::from_seed(arr))
            }
            Err(keyring::Error::NoEntry) => {
                let id = DeviceIdentity::generate();
                let seed_hex = Zeroizing::new(hex::encode(id.seed_bytes()));
                entry
                    .set_password(&seed_hex)
                    .map_err(|e| CoreError::Config(format!("keyring store seed failed: {e}")))?;
                Ok(id)
            }
            Err(err) => Err(CoreError::Config(format!(
                "keyring read seed failed: {err}"
            ))),
        }
    }

    fn issue_and_store_token(
        &mut self,
        device_id: &str,
        name: &str,
        pubkey_hex: &str,
    ) -> Result<Zeroizing<String>, CoreError> {
        let mut map = self.load_devices_map()?;
        let token = generate_token();
        map.insert(
            device_id.to_string(),
            TrustedDevice {
                device_id: device_id.to_string(),
                name: name.to_string(),
                pubkey_hex: pubkey_hex.to_string(),
                token_hash_hex: hash_token(&token),
                revoked: false,
            },
        );
        self.save_devices_map(&map)?;
        Ok(token)
    }

    fn verify_device(&self, device_id: &str, token: &str) -> Result<bool, CoreError> {
        let map = self.load_devices_map()?;
        let Some(dev) = map.get(device_id) else {
            return Ok(false);
        };
        if dev.revoked {
            return Ok(false);
        }
        let candidate_hash = Zeroizing::new(hash_token(token));
        Ok(constant_time_eq(
            dev.token_hash_hex.as_bytes(),
            candidate_hash.as_bytes(),
        ))
    }

    fn revoke_device(&mut self, device_id: &str) -> Result<bool, CoreError> {
        let mut map = self.load_devices_map()?;
        if let Some(dev) = map.get_mut(device_id) {
            dev.revoked = true;
            self.save_devices_map(&map)?;
            return Ok(true);
        }
        Ok(false)
    }

    fn list_devices(&self) -> Result<Vec<TrustedDevice>, CoreError> {
        let map = self.load_devices_map()?;
        Ok(map.into_values().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_store_issues_verifies_and_revokes_device() {
        let mut store = InMemoryTrustStore::default();
        let peer = DeviceIdentity::generate();
        let dev_id = peer.device_id();

        let token = store
            .issue_and_store_token(&dev_id, "Test Laptop", &peer.public_key_hex())
            .expect("issue token");

        assert!(store.verify_device(&dev_id, &token).expect("verify ok"));
        assert!(!store
            .verify_device(&dev_id, "wrong-token")
            .expect("wrong token"));

        assert!(store.revoke_device(&dev_id).expect("revoke"));
        assert!(!store
            .verify_device(&dev_id, &token)
            .expect("revoked must fail"));
    }
}
