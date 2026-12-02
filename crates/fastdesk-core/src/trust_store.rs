use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

use rand::{Rng, RngExt};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::auth::DeviceIdentity;
use crate::CoreError;

const KEYRING_SERVICE: &str = "fastdesk";
const KEYRING_IDENTITY_USER: &str = "device-identity-seed";
const KEYRING_MASTER_KEY_USER: &str = "trust-store-master-key-hex";
const KEYRING_TRUSTED_USER: &str = "trusted-devices-toml";
const KEYRING_TRUSTED_HOSTS_USER: &str = "trusted-hosts-toml";
const ENCRYPTED_FILE_MAGIC: &[u8; 4] = b"FDT1";
const TRUSTED_DEVICES_AAD: &[u8] = b"fastdesk-trusted-devices-v1";
const TRUSTED_HOSTS_AAD: &[u8] = b"fastdesk-trusted-hosts-v1";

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
///
/// Stores the 256-bit AES-GCM master key (64 hex chars, well within Windows Credential Manager's
/// 2560-byte blob limit) in `keyring` and persists arbitrarily large device/host lists in
/// authenticated encrypted files (`FDT1` + nonce + AES-256-GCM ciphertext).
pub struct KeyringTrustStore {
    service: String,
    store_dir: PathBuf,
}

impl Default for KeyringTrustStore {
    fn default() -> Self {
        Self::new(KEYRING_SERVICE)
    }
}

fn default_trust_store_dir() -> PathBuf {
    if let Some(base) = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("APPDATA"))
        .filter(|v| !v.is_empty())
    {
        return PathBuf::from(base).join("FastDesk").join("trust");
    }
    std::env::temp_dir().join("FastDesk").join("trust")
}

fn sanitize_store_prefix(service: &str) -> String {
    let out: String = service
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() {
        "fastdesk".to_string()
    } else {
        out
    }
}

fn seal_trust_toml(
    key_bytes: &[u8; 32],
    aad: &[u8],
    toml_text: &str,
) -> Result<Vec<u8>, CoreError> {
    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes)
        .map_err(|_| CoreError::Config("invalid trust store master key".into()))?;
    let aead_key = LessSafeKey::new(unbound);

    let mut nonce_bytes = [0u8; 12];
    rand::rng().fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);

    let mut in_out = Zeroizing::new(toml_text.as_bytes().to_vec());
    aead_key
        .seal_in_place_append_tag(nonce, Aad::from(aad), &mut *in_out)
        .map_err(|_| CoreError::Config("trust store encryption failed".into()))?;

    let mut blob =
        Vec::with_capacity(ENCRYPTED_FILE_MAGIC.len() + nonce_bytes.len() + in_out.len());
    blob.extend_from_slice(ENCRYPTED_FILE_MAGIC);
    blob.extend_from_slice(&nonce_bytes);
    blob.extend_from_slice(&in_out);
    Ok(blob)
}

fn open_trust_toml(
    key_bytes: &[u8; 32],
    aad: &[u8],
    blob: &[u8],
) -> Result<Zeroizing<String>, CoreError> {
    let header_len = ENCRYPTED_FILE_MAGIC.len() + 12;
    if blob.len() < header_len || &blob[..ENCRYPTED_FILE_MAGIC.len()] != ENCRYPTED_FILE_MAGIC {
        return Err(CoreError::Config(
            "invalid encrypted trust store header".into(),
        ));
    }
    let mut nonce_bytes = [0u8; 12];
    nonce_bytes.copy_from_slice(&blob[ENCRYPTED_FILE_MAGIC.len()..header_len]);
    let nonce = Nonce::assume_unique_for_key(nonce_bytes);

    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes)
        .map_err(|_| CoreError::Config("invalid trust store master key".into()))?;
    let aead_key = LessSafeKey::new(unbound);

    let mut ciphertext = Zeroizing::new(blob[header_len..].to_vec());
    let plain = aead_key
        .open_in_place(nonce, Aad::from(aad), &mut ciphertext)
        .map_err(|_| CoreError::Config("trust store decryption/auth failed".into()))?;
    let text = std::str::from_utf8(plain)
        .map_err(|e| CoreError::Config(format!("invalid trust store utf8: {e}")))?
        .to_string();
    Ok(Zeroizing::new(text))
}

fn write_encrypted_file_atomic(
    path: &Path,
    key_bytes: &[u8; 32],
    aad: &[u8],
    toml_text: &str,
) -> Result<(), CoreError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| CoreError::Config(format!("create trust dir failed: {e}")))?;
    }
    let blob = seal_trust_toml(key_bytes, aad, toml_text)?;
    let tmp_path = path.with_extension("enc.tmp");
    std::fs::write(&tmp_path, &blob)
        .map_err(|e| CoreError::Config(format!("write temp trust file failed: {e}")))?;
    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(CoreError::Config(format!(
            "replace trust file failed: {err}"
        )));
    }
    Ok(())
}

fn read_encrypted_file(
    path: &Path,
    key_bytes: &[u8; 32],
    aad: &[u8],
) -> Result<Option<Zeroizing<String>>, CoreError> {
    match std::fs::read(path) {
        Ok(blob) => Ok(Some(open_trust_toml(key_bytes, aad, &blob)?)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(CoreError::Config(format!("read trust file failed: {err}"))),
    }
}

impl KeyringTrustStore {
    pub fn new(service: impl Into<String>) -> Self {
        Self::with_store_dir(service, default_trust_store_dir())
    }

    pub fn with_store_dir(service: impl Into<String>, store_dir: impl Into<PathBuf>) -> Self {
        Self {
            service: service.into(),
            store_dir: store_dir.into(),
        }
    }

    fn devices_file_path(&self) -> PathBuf {
        self.store_dir.join(format!(
            "{}-devices.enc",
            sanitize_store_prefix(&self.service)
        ))
    }

    fn hosts_file_path(&self) -> PathBuf {
        self.store_dir.join(format!(
            "{}-hosts.enc",
            sanitize_store_prefix(&self.service)
        ))
    }

    fn load_or_create_master_key(&self) -> Result<Zeroizing<[u8; 32]>, CoreError> {
        let entry = keyring::Entry::new(&self.service, KEYRING_MASTER_KEY_USER)
            .map_err(|e| CoreError::Config(format!("keyring master key entry failed: {e}")))?;

        match entry.get_password() {
            Ok(key_hex) => {
                let key_hex = Zeroizing::new(key_hex);
                let raw = Zeroizing::new(
                    hex::decode(key_hex.trim())
                        .map_err(|e| CoreError::Config(format!("invalid master key hex: {e}")))?,
                );
                let arr: [u8; 32] = raw
                    .as_slice()
                    .try_into()
                    .map_err(|_| CoreError::Config("invalid master key length".into()))?;
                Ok(Zeroizing::new(arr))
            }
            Err(keyring::Error::NoEntry) => {
                let mut arr = Zeroizing::new([0u8; 32]);
                rand::rng().fill_bytes(&mut *arr);
                let key_hex = Zeroizing::new(hex::encode(*arr));
                entry.set_password(&key_hex).map_err(|e| {
                    CoreError::Config(format!("keyring store master key failed: {e}"))
                })?;
                Ok(arr)
            }
            Err(err) => Err(CoreError::Config(format!(
                "keyring master key read failed: {err}"
            ))),
        }
    }

    fn load_devices_map(&self) -> Result<HashMap<String, TrustedDevice>, CoreError> {
        let path = self.devices_file_path();
        let key = self.load_or_create_master_key()?;
        if let Some(raw_toml) = read_encrypted_file(&path, &key, TRUSTED_DEVICES_AAD)? {
            let list: TrustedDeviceList = toml::from_str(&raw_toml)
                .map_err(|e| CoreError::Config(format!("invalid trusted store toml: {e}")))?;
            return Ok(list
                .devices
                .into_iter()
                .map(|d| (d.device_id.clone(), d))
                .collect());
        }

        // One-time migration from legacy monolithic Windows Credential Manager entry.
        let entry = keyring::Entry::new(&self.service, KEYRING_TRUSTED_USER)
            .map_err(|e| CoreError::Config(format!("keyring entry failed: {e}")))?;
        match entry.get_password() {
            Ok(raw_toml) => {
                let raw_toml = Zeroizing::new(raw_toml);
                let list: TrustedDeviceList = toml::from_str(&raw_toml)
                    .map_err(|e| CoreError::Config(format!("invalid trusted store toml: {e}")))?;
                let map: HashMap<String, TrustedDevice> = list
                    .devices
                    .into_iter()
                    .map(|d| (d.device_id.clone(), d))
                    .collect();
                self.save_devices_map(&map)?;
                let _ = entry.delete_credential();
                Ok(map)
            }
            Err(keyring::Error::NoEntry) => Ok(HashMap::new()),
            Err(err) => Err(CoreError::Config(format!("keyring read failed: {err}"))),
        }
    }

    fn save_devices_map(&self, map: &HashMap<String, TrustedDevice>) -> Result<(), CoreError> {
        let key = self.load_or_create_master_key()?;
        let payload = TrustedDeviceList {
            devices: map.values().cloned().collect(),
        };
        let raw_toml = Zeroizing::new(
            toml::to_string(&payload)
                .map_err(|e| CoreError::Config(format!("serialize trusted store failed: {e}")))?,
        );
        write_encrypted_file_atomic(
            &self.devices_file_path(),
            &key,
            TRUSTED_DEVICES_AAD,
            &raw_toml,
        )
    }

    fn load_hosts_map(&self) -> Result<HashMap<String, TrustedHost>, CoreError> {
        let path = self.hosts_file_path();
        let key = self.load_or_create_master_key()?;
        if let Some(raw_toml) = read_encrypted_file(&path, &key, TRUSTED_HOSTS_AAD)? {
            let list: TrustedHostList = toml::from_str(&raw_toml)
                .map_err(|e| CoreError::Config(format!("invalid trusted hosts toml: {e}")))?;
            return Ok(list
                .hosts
                .into_iter()
                .map(|h| (h.device_id.clone(), h))
                .collect());
        }

        // One-time migration from legacy monolithic Windows Credential Manager entry.
        let entry = keyring::Entry::new(&self.service, KEYRING_TRUSTED_HOSTS_USER)
            .map_err(|e| CoreError::Config(format!("keyring hosts entry failed: {e}")))?;
        match entry.get_password() {
            Ok(raw_toml) => {
                let raw_toml = Zeroizing::new(raw_toml);
                let list: TrustedHostList = toml::from_str(&raw_toml)
                    .map_err(|e| CoreError::Config(format!("invalid trusted hosts toml: {e}")))?;
                let map: HashMap<String, TrustedHost> = list
                    .hosts
                    .into_iter()
                    .map(|h| (h.device_id.clone(), h))
                    .collect();
                self.save_hosts_map(&map)?;
                let _ = entry.delete_credential();
                Ok(map)
            }
            Err(keyring::Error::NoEntry) => Ok(HashMap::new()),
            Err(err) => Err(CoreError::Config(format!(
                "keyring hosts read failed: {err}"
            ))),
        }
    }

    fn save_hosts_map(&self, map: &HashMap<String, TrustedHost>) -> Result<(), CoreError> {
        let key = self.load_or_create_master_key()?;
        let payload = TrustedHostList {
            hosts: map.values().cloned().collect(),
        };
        let raw_toml = Zeroizing::new(
            toml::to_string(&payload)
                .map_err(|e| CoreError::Config(format!("serialize trusted hosts failed: {e}")))?,
        );
        write_encrypted_file_atomic(&self.hosts_file_path(), &key, TRUSTED_HOSTS_AAD, &raw_toml)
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

    #[test]
    fn encrypted_trust_file_handles_many_devices_exceeding_2560_bytes() {
        let dir = std::env::temp_dir().join(format!("fastdesk_trust_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let devices_path = dir.join("fastdesk-devices.enc");
        let hosts_path = dir.join("fastdesk-hosts.enc");

        let key = [0x42u8; 32];
        let devices: Vec<TrustedDevice> = (0..30)
            .map(|i| TrustedDevice {
                device_id: format!("dev-{i:04}-abcdef0123456789"),
                name: format!("Friend-PC-{i:02}"),
                pubkey_hex: "aa".repeat(32),
                token_hash_hex: "bb".repeat(32),
                revoked: i % 7 == 0,
            })
            .collect();
        let hosts: Vec<TrustedHost> = (0..30)
            .map(|i| TrustedHost {
                device_id: format!("host-{i:04}-0123456789abcdef"),
                name: format!("Remote-Host-{i:02}"),
                pubkey_hex: "cc".repeat(32),
                room_id: format!("fd-room{i:02}"),
                auth_token: "secret-auth-token-value-123456".into(),
                mac_address: Some(format!("AA:BB:CC:DD:EE:{i:02X}")),
            })
            .collect();

        let dev_toml = toml::to_string(&TrustedDeviceList {
            devices: devices.clone(),
        })
        .expect("serialize devices");
        let host_toml = toml::to_string(&TrustedHostList {
            hosts: hosts.clone(),
        })
        .expect("serialize hosts");
        assert!(dev_toml.len() > 2560);
        assert!(host_toml.len() > 2560);

        write_encrypted_file_atomic(&devices_path, &key, TRUSTED_DEVICES_AAD, &dev_toml)
            .expect("write devices");
        write_encrypted_file_atomic(&hosts_path, &key, TRUSTED_HOSTS_AAD, &host_toml)
            .expect("write hosts");

        let read_dev = read_encrypted_file(&devices_path, &key, TRUSTED_DEVICES_AAD)
            .expect("read devices")
            .expect("present");
        let parsed_dev: TrustedDeviceList = toml::from_str(&read_dev).expect("parse devices");
        assert_eq!(parsed_dev.devices, devices);

        let read_host = read_encrypted_file(&hosts_path, &key, TRUSTED_HOSTS_AAD)
            .expect("read hosts")
            .expect("present");
        let parsed_host: TrustedHostList = toml::from_str(&read_host).expect("parse hosts");
        assert_eq!(parsed_host.hosts, hosts);

        // Wrong AAD (file swap) must fail authentication
        assert!(read_encrypted_file(&devices_path, &key, TRUSTED_HOSTS_AAD).is_err());

        // Tampered ciphertext must fail authentication
        let mut raw = std::fs::read(&devices_path).expect("raw bytes");
        let last = raw.len() - 1;
        raw[last] ^= 0xFF;
        std::fs::write(&devices_path, &raw).expect("tamper write");
        assert!(read_encrypted_file(&devices_path, &key, TRUSTED_DEVICES_AAD).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
