use std::collections::HashMap;
use std::fmt;

use rand::RngExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::auth::DeviceIdentity;
use crate::CoreError;

const KEYRING_SERVICE: &str = "fastdesk";
const KEYRING_IDENTITY_USER: &str = "device-identity-seed";
const KEYRING_TRUSTED_USER: &str = "trusted-devices-toml";
const KEYRING_TRUSTED_HOSTS_USER: &str = "trusted-hosts-toml";

#[derive(Serialize, Deserialize)]
struct TrustedDeviceList {
    #[serde(default)]
    devices: Vec<TrustedDevice>,
}

#[derive(Serialize, Deserialize)]
struct TrustedHostList {
    #[serde(default)]
    hosts: Vec<TrustedHost>,
}

/// Host-side metadata stored for a paired Client device (never stores plaintext tokens).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedDevice {
    pub device_id: String,
    pub name: String,
    pub pubkey_hex: String,
    pub token_hash_hex: String,
    pub revoked: bool,
}

/// Client-side metadata stored for a trusted remote Host (redacts `auth_token` in `Debug`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedHost {
    pub device_id: String,
    pub name: String,
    pub pubkey_hex: String,
    pub room_id: String,
    pub auth_token: String,
    #[serde(default)]
    pub mac_address: Option<String>,
}

impl fmt::Debug for TrustedHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrustedHost")
            .field("device_id", &self.device_id)
            .field("name", &self.name)
            .field("pubkey_hex", &self.pubkey_hex)
            .field("room_id", &self.room_id)
            .field("mac_address", &self.mac_address)
            .field("auth_token", &"[REDACTED]")
            .finish()
    }
}

/// Persistent trust store abstraction for device identity and Host-side paired client tokens.
pub trait TrustStore {
    fn load_or_create_identity(&self) -> Result<DeviceIdentity, CoreError>;
    fn issue_and_store_token(
        &mut self,
        device_id: &str,
        name: &str,
        pubkey_hex: &str,
    ) -> Result<Zeroizing<String>, CoreError>;
    fn verify_device(&self, device_id: &str, token: &str) -> Result<bool, CoreError>;
    fn verify_device_with_pubkey(
        &self,
        device_id: &str,
        pubkey_hex: &str,
        token: &str,
    ) -> Result<bool, CoreError>;
    fn is_device_trusted_pubkey(
        &self,
        device_id: &str,
        pubkey_hex: &str,
    ) -> Result<bool, CoreError>;
    fn revoke_device(&mut self, device_id: &str) -> Result<bool, CoreError>;
    fn remove_device(&mut self, device_id: &str) -> Result<bool, CoreError>;
    fn list_devices(&self) -> Result<Vec<TrustedDevice>, CoreError>;
}

/// Client-side persistent trust store abstraction for remote Hosts.
pub trait ClientTrustStore {
    fn store_trusted_host(&mut self, host: TrustedHost) -> Result<(), CoreError>;
    fn get_trusted_host(&self, device_id: &str) -> Result<Option<TrustedHost>, CoreError>;
    fn list_trusted_hosts(&self) -> Result<Vec<TrustedHost>, CoreError>;
    fn remove_trusted_host(&mut self, device_id: &str) -> Result<bool, CoreError>;
}

/// Loads the persistent `DeviceIdentity` from OS keyring, falling back cleanly if unavailable.
pub fn load_or_create_persistent_identity() -> DeviceIdentity {
    match KeyringTrustStore::default().load_or_create_identity() {
        Ok(id) => id,
        Err(err) => {
            tracing::warn!(
                session_id = "auth",
                event = "keyring_identity_fallback",
                error = %err,
                "Failed to access OS keyring for DeviceIdentity; using ephemeral session identity"
            );
            DeviceIdentity::generate()
        }
    }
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
    hosts: HashMap<String, TrustedHost>,
}

impl InMemoryTrustStore {
    pub fn with_identity_seed(seed: [u8; 32]) -> Self {
        Self {
            identity_seed: Some(Zeroizing::new(seed)),
            devices: HashMap::new(),
            hosts: HashMap::new(),
        }
    }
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
            pubkey_hex: pubkey_hex.trim().to_ascii_lowercase(),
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

    fn verify_device_with_pubkey(
        &self,
        device_id: &str,
        pubkey_hex: &str,
        token: &str,
    ) -> Result<bool, CoreError> {
        let Some(dev) = self.devices.get(device_id) else {
            return Ok(false);
        };
        if dev.revoked {
            return Ok(false);
        }
        let norm_stored = dev.pubkey_hex.trim().to_ascii_lowercase();
        let norm_cand = pubkey_hex.trim().to_ascii_lowercase();
        if !constant_time_eq(norm_stored.as_bytes(), norm_cand.as_bytes()) {
            return Ok(false);
        }
        let candidate_hash = Zeroizing::new(hash_token(token));
        Ok(constant_time_eq(
            dev.token_hash_hex.as_bytes(),
            candidate_hash.as_bytes(),
        ))
    }

    fn is_device_trusted_pubkey(
        &self,
        device_id: &str,
        pubkey_hex: &str,
    ) -> Result<bool, CoreError> {
        let Some(dev) = self.devices.get(device_id) else {
            return Ok(false);
        };
        if dev.revoked {
            return Ok(false);
        }
        let norm_stored = dev.pubkey_hex.trim().to_ascii_lowercase();
        let norm_cand = pubkey_hex.trim().to_ascii_lowercase();
        Ok(constant_time_eq(
            norm_stored.as_bytes(),
            norm_cand.as_bytes(),
        ))
    }

    fn revoke_device(&mut self, device_id: &str) -> Result<bool, CoreError> {
        if let Some(dev) = self.devices.get_mut(device_id) {
            dev.revoked = true;
            return Ok(true);
        }
        Ok(false)
    }

    fn remove_device(&mut self, device_id: &str) -> Result<bool, CoreError> {
        Ok(self.devices.remove(device_id).is_some())
    }

    fn list_devices(&self) -> Result<Vec<TrustedDevice>, CoreError> {
        Ok(self.devices.values().cloned().collect())
    }
}

impl ClientTrustStore for InMemoryTrustStore {
    fn store_trusted_host(&mut self, host: TrustedHost) -> Result<(), CoreError> {
        self.hosts.insert(host.device_id.clone(), host);
        Ok(())
    }

    fn get_trusted_host(&self, device_id: &str) -> Result<Option<TrustedHost>, CoreError> {
        Ok(self.hosts.get(device_id).cloned())
    }

    fn list_trusted_hosts(&self) -> Result<Vec<TrustedHost>, CoreError> {
        let mut out: Vec<TrustedHost> = self.hosts.values().cloned().collect();
        out.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then_with(|| a.device_id.cmp(&b.device_id))
        });
        Ok(out)
    }

    fn remove_trusted_host(&mut self, device_id: &str) -> Result<bool, CoreError> {
        Ok(self.hosts.remove(device_id).is_some())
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

    fn load_hosts_map(&self) -> Result<HashMap<String, TrustedHost>, CoreError> {
        let entry = keyring::Entry::new(&self.service, KEYRING_TRUSTED_HOSTS_USER)
            .map_err(|e| CoreError::Config(format!("keyring hosts entry failed: {e}")))?;
        match entry.get_password() {
            Ok(raw_toml) => {
                let raw_toml = Zeroizing::new(raw_toml);
                let list: TrustedHostList = toml::from_str(&raw_toml)
                    .map_err(|e| CoreError::Config(format!("invalid trusted hosts toml: {e}")))?;
                Ok(list
                    .hosts
                    .into_iter()
                    .map(|h| (h.device_id.clone(), h))
                    .collect())
            }
            Err(keyring::Error::NoEntry) => Ok(HashMap::new()),
            Err(err) => Err(CoreError::Config(format!(
                "keyring hosts read failed: {err}"
            ))),
        }
    }

    fn save_hosts_map(&self, map: &HashMap<String, TrustedHost>) -> Result<(), CoreError> {
        let entry = keyring::Entry::new(&self.service, KEYRING_TRUSTED_HOSTS_USER)
            .map_err(|e| CoreError::Config(format!("keyring hosts entry failed: {e}")))?;
        let payload = TrustedHostList {
            hosts: map.values().cloned().collect(),
        };
        let raw_toml = Zeroizing::new(
            toml::to_string(&payload)
                .map_err(|e| CoreError::Config(format!("serialize trusted hosts failed: {e}")))?,
        );
        entry
            .set_password(&raw_toml)
            .map_err(|e| CoreError::Config(format!("keyring hosts write failed: {e}")))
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
                pubkey_hex: pubkey_hex.trim().to_ascii_lowercase(),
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

    fn verify_device_with_pubkey(
        &self,
        device_id: &str,
        pubkey_hex: &str,
        token: &str,
    ) -> Result<bool, CoreError> {
        let map = self.load_devices_map()?;
        let Some(dev) = map.get(device_id) else {
            return Ok(false);
        };
        if dev.revoked {
            return Ok(false);
        }
        let norm_stored = dev.pubkey_hex.trim().to_ascii_lowercase();
        let norm_cand = pubkey_hex.trim().to_ascii_lowercase();
        if !constant_time_eq(norm_stored.as_bytes(), norm_cand.as_bytes()) {
            return Ok(false);
        }
        let candidate_hash = Zeroizing::new(hash_token(token));
        Ok(constant_time_eq(
            dev.token_hash_hex.as_bytes(),
            candidate_hash.as_bytes(),
        ))
    }

    fn is_device_trusted_pubkey(
        &self,
        device_id: &str,
        pubkey_hex: &str,
    ) -> Result<bool, CoreError> {
        let map = self.load_devices_map()?;
        let Some(dev) = map.get(device_id) else {
            return Ok(false);
        };
        if dev.revoked {
            return Ok(false);
        }
        let norm_stored = dev.pubkey_hex.trim().to_ascii_lowercase();
        let norm_cand = pubkey_hex.trim().to_ascii_lowercase();
        Ok(constant_time_eq(
            norm_stored.as_bytes(),
            norm_cand.as_bytes(),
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

    fn remove_device(&mut self, device_id: &str) -> Result<bool, CoreError> {
        let mut map = self.load_devices_map()?;
        if map.remove(device_id).is_some() {
            self.save_devices_map(&map)?;
            return Ok(true);
        }
        Ok(false)
    }

    fn list_devices(&self) -> Result<Vec<TrustedDevice>, CoreError> {
        let map = self.load_devices_map()?;
        let mut out: Vec<TrustedDevice> = map.into_values().collect();
        out.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then_with(|| a.device_id.cmp(&b.device_id))
        });
        Ok(out)
    }
}

impl ClientTrustStore for KeyringTrustStore {
    fn store_trusted_host(&mut self, mut host: TrustedHost) -> Result<(), CoreError> {
        host.pubkey_hex = host.pubkey_hex.trim().to_ascii_lowercase();
        let mut map = self.load_hosts_map()?;
        map.insert(host.device_id.clone(), host);
        self.save_hosts_map(&map)
    }

    fn get_trusted_host(&self, device_id: &str) -> Result<Option<TrustedHost>, CoreError> {
        let map = self.load_hosts_map()?;
        Ok(map.get(device_id).cloned())
    }

    fn list_trusted_hosts(&self) -> Result<Vec<TrustedHost>, CoreError> {
        let map = self.load_hosts_map()?;
        let mut out: Vec<TrustedHost> = map.into_values().collect();
        out.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then_with(|| a.device_id.cmp(&b.device_id))
        });
        Ok(out)
    }

    fn remove_trusted_host(&mut self, device_id: &str) -> Result<bool, CoreError> {
        let mut map = self.load_hosts_map()?;
        if map.remove(device_id).is_some() {
            self.save_hosts_map(&map)?;
            return Ok(true);
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_store_issues_verifies_and_revokes_device() {
        let mut store = InMemoryTrustStore::default();
        let peer = DeviceIdentity::generate();
        let other = DeviceIdentity::generate();
        let dev_id = peer.device_id();

        let token = store
            .issue_and_store_token(&dev_id, "Test Laptop", &peer.public_key_hex())
            .expect("issue token");

        assert!(store.verify_device(&dev_id, &token).expect("verify ok"));
        assert!(store
            .verify_device_with_pubkey(&dev_id, &peer.public_key_hex(), &token)
            .expect("verify with pubkey ok"));
        assert!(!store
            .verify_device_with_pubkey(&dev_id, &other.public_key_hex(), &token)
            .expect("mismatched pubkey must fail"));
        assert!(!store
            .verify_device(&dev_id, "wrong-token")
            .expect("wrong token"));

        assert!(store.revoke_device(&dev_id).expect("revoke"));
        assert!(!store
            .verify_device(&dev_id, &token)
            .expect("revoked must fail"));
        assert!(store.remove_device(&dev_id).expect("remove"));
        assert!(store.list_devices().expect("list").is_empty());
    }

    #[test]
    fn client_trust_store_stores_lists_removes_and_redacts_token() {
        let mut store = InMemoryTrustStore::default();
        let host = DeviceIdentity::generate();
        let entry = TrustedHost {
            device_id: host.device_id(),
            name: "Home-PC".into(),
            pubkey_hex: host.public_key_hex(),
            room_id: "fd-abc123".into(),
            auth_token: "super-secret-token-value".into(),
            mac_address: Some("AA:BB:CC:DD:EE:FF".into()),
        };
        let dbg = format!("{entry:?}");
        assert!(!dbg.contains("super-secret-token-value"));
        assert!(dbg.contains("[REDACTED]"));

        store.store_trusted_host(entry.clone()).expect("store host");
        assert_eq!(store.list_trusted_hosts().expect("list").len(), 1);
        assert_eq!(
            store.get_trusted_host(&host.device_id()).expect("get"),
            Some(entry)
        );
        assert!(store
            .remove_trusted_host(&host.device_id())
            .expect("remove"));
        assert!(store.list_trusted_hosts().expect("list").is_empty());
    }
}
