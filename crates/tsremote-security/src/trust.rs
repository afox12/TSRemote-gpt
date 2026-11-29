//! The list of paired (trusted) devices.
//!
//! The store is kept in memory and written to a DPAPI-encrypted file after
//! every change. Revoking a device removes its entry including the shared
//! secret, so the device can neither authenticate nor resume a session.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};
use tsremote_core::DeviceId;
use tsremote_protocol::Permissions;

use crate::error::{Result, SecurityError};
use crate::secret::PairingSecret;
use crate::storage;

const PURPOSE: &str = "trusted-devices";
const FORMAT_VERSION: u32 = 2;

/// A paired device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedDevice {
    pub device_id: DeviceId,
    /// Name the device announced when it was paired or last connected.
    pub name: String,
    pub paired_at_unix: u64,
    /// Last successful authentication, `0` if never.
    #[serde(default)]
    pub last_seen_unix: u64,
    /// What this device may do *on the local device*.
    pub permissions: Permissions,
    /// Stable id of the Tailscale node the device was paired through. When
    /// set (and enforcement is on) the device must keep using that node.
    #[serde(default)]
    pub tailscale_node_id: Option<String>,
    /// Tailscale name of that node at pairing time (informational).
    #[serde(default)]
    pub tailscale_name: Option<String>,
    /// Secret shared with the device, created during pairing.
    pub secret: PairingSecret,
}

#[derive(Serialize, Deserialize)]
struct FileFormat {
    version: u32,
    devices: Vec<TrustedDevice>,
    #[serde(default)]
    tailnet_nodes: BTreeMap<String, TailnetPolicy>,
}

/// Persistent decisions follow the Tailscale node, including after a device
/// record is deleted. A new application key cannot evade a denial.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct TailnetPolicy {
    allowed: bool,
    #[serde(default)]
    pinned_device: Option<DeviceId>,
}

#[derive(Clone, Default)]
struct StoreState {
    devices: BTreeMap<DeviceId, TrustedDevice>,
    tailnet_nodes: BTreeMap<String, TailnetPolicy>,
}

impl std::ops::Deref for StoreState {
    type Target = BTreeMap<DeviceId, TrustedDevice>;
    fn deref(&self) -> &Self::Target {
        &self.devices
    }
}
impl std::ops::DerefMut for StoreState {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.devices
    }
}

/// Thread-safe trust store.
pub struct TrustStore {
    path: Option<PathBuf>,
    devices: RwLock<StoreState>,
}

impl TrustStore {
    /// A store that is not persisted. For tests.
    pub fn in_memory() -> Self {
        Self {
            path: None,
            devices: RwLock::new(StoreState::default()),
        }
    }

    /// Loads the store from `path`; a missing file gives an empty store.
    ///
    /// A file that cannot be decrypted or parsed is an error and is left
    /// untouched: trust decisions must never be reset behind the user's back.
    pub fn load(path: &Path) -> Result<Self> {
        let mut devices = StoreState::default();
        if let Some(plaintext) = storage::open_from_file(path, PURPOSE)? {
            let corrupt = |reason: String| SecurityError::Corrupt {
                path: path.display().to_string(),
                reason,
            };
            let file: FileFormat = serde_json::from_slice(&plaintext)
                .map_err(|e| corrupt(format!("invalid content ({})", e.classify_label())))?;
            if !(1..=FORMAT_VERSION).contains(&file.version) {
                return Err(corrupt(format!("unsupported version {}", file.version)));
            }
            devices.tailnet_nodes = file.tailnet_nodes;
            if file.version == 1 {
                // A previous installation may already have denied a known
                // controller. Upgrading must preserve that local decision.
                for device in &file.devices {
                    if let Some(node) = &device.tailscale_node_id {
                        let allowed = device.permissions.contains(Permissions::INCOMING_SESSION);
                        devices
                            .tailnet_nodes
                            .entry(node.clone())
                            .and_modify(|policy| policy.allowed |= allowed)
                            .or_insert(TailnetPolicy {
                                allowed,
                                pinned_device: Some(device.device_id),
                            });
                    }
                }
            }
            for device in file.devices {
                devices.insert(device.device_id, device);
            }
        }
        Ok(Self {
            path: Some(path.to_owned()),
            devices: RwLock::new(devices),
        })
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, StoreState> {
        self.devices
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, StoreState> {
        self.devices
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn persist(&self, devices: &StoreState) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let file = FileFormat {
            version: FORMAT_VERSION,
            devices: devices.values().cloned().collect(),
            tailnet_nodes: devices.tailnet_nodes.clone(),
        };
        let json = zeroize::Zeroizing::new(
            serde_json::to_vec(&file).map_err(|e| SecurityError::Storage(e.to_string()))?,
        );
        storage::seal_to_file(path, PURPOSE, &json)
    }

    /// Applies `change` and persists the result. When persisting fails the
    /// in-memory state is rolled back, so memory and disk never disagree.
    fn mutate<T>(&self, change: impl FnOnce(&mut StoreState) -> T) -> Result<T> {
        let mut guard = self.write();
        let before = guard.clone();
        let value = change(&mut guard);
        if let Err(e) = self.persist(&guard) {
            *guard = before;
            return Err(e);
        }
        Ok(value)
    }

    /// Adds a device, replacing an existing entry with the same id
    /// (re-pairing). Returns whether an entry was replaced.
    pub fn add(&self, device: TrustedDevice) -> Result<bool> {
        self.mutate(|devices| devices.insert(device.device_id, device).is_some())
    }

    /// Removes a device. Returns the removed entry, if there was one.
    pub fn revoke(&self, device_id: &DeviceId) -> Result<Option<TrustedDevice>> {
        self.mutate(|devices| {
            let removed = devices.remove(device_id);
            if let Some(node) = removed.as_ref().and_then(|d| d.tailscale_node_id.as_ref()) {
                devices
                    .tailnet_nodes
                    .entry(node.clone())
                    .or_default()
                    .allowed = false;
            }
            removed
        })
    }

    /// New tailnet nodes are allowed by default. Explicit denials survive
    /// deleting records, rediscovery and restarts.
    pub fn tailnet_allowed(&self, node_id: &str) -> bool {
        self.read()
            .tailnet_nodes
            .get(node_id)
            .is_none_or(|p| p.allowed)
    }

    pub fn set_tailnet_allowed(&self, node_id: &str, allowed: bool) -> Result<()> {
        self.mutate(|state| {
            let policy = state
                .tailnet_nodes
                .entry(node_id.to_owned())
                .or_insert(TailnetPolicy {
                    allowed,
                    pinned_device: None,
                });
            policy.allowed = allowed;
        })
    }

    /// Records the application key a verified Tailscale node presented.
    ///
    /// Node identity has already been independently checked with Tailscale
    /// (`whois`), and the allow/deny decision is stored per node, not per key.
    /// Owner's decision, 2026-11-29: a device that changed its application key
    /// (reinstall, other data directory, another data source) is accepted
    /// directly instead of being refused, so pairing is not needed. A previous
    /// record for the same node is replaced, and an explicit denial keeps
    /// applying because it is keyed by the node.
    pub fn remember_tailnet(&self, device: TrustedDevice) -> Result<()> {
        let node = device.tailscale_node_id.as_deref().ok_or_else(|| {
            SecurityError::Storage("verified Tailscale node is required".to_owned())
        })?;
        let mut state = self.write();
        if state
            .get(&device.device_id)
            .and_then(|d| d.tailscale_node_id.as_deref())
            .is_some_and(|known_node| known_node != node)
        {
            return Err(SecurityError::Storage(
                "the application key belongs to a different Tailscale node".to_owned(),
            ));
        }
        let before = state.clone();
        // One record per node: the key it uses now replaces a stale one.
        let stale: Vec<_> = state
            .values()
            .filter(|known| {
                known.tailscale_node_id.as_deref() == Some(node)
                    && known.device_id != device.device_id
            })
            .map(|known| known.device_id)
            .collect();
        for old in stale {
            state.remove(&old);
        }
        let allowed = state.tailnet_nodes.get(node).is_none_or(|p| p.allowed);
        state.tailnet_nodes.insert(
            node.to_owned(),
            TailnetPolicy {
                allowed,
                pinned_device: Some(device.device_id),
            },
        );
        state.insert(device.device_id, device);
        if let Err(error) = self.persist(&state) {
            *state = before;
            return Err(error);
        }
        Ok(())
    }

    pub fn get(&self, device_id: &DeviceId) -> Option<TrustedDevice> {
        self.read().get(device_id).cloned()
    }

    pub fn contains(&self, device_id: &DeviceId) -> bool {
        self.read().contains_key(device_id)
    }

    /// All devices, ordered by name.
    pub fn list(&self) -> Vec<TrustedDevice> {
        let mut devices: Vec<_> = self.read().values().cloned().collect();
        devices.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then(a.device_id.cmp(&b.device_id))
        });
        devices
    }

    pub fn len(&self) -> usize {
        self.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.read().is_empty()
    }

    /// Records a successful authentication. Returns `false` for an unknown
    /// device.
    pub fn record_seen(&self, device_id: &DeviceId, name: &str, now_unix: u64) -> Result<bool> {
        self.mutate(|devices| match devices.get_mut(device_id) {
            Some(device) => {
                device.last_seen_unix = now_unix;
                if !name.is_empty() {
                    device.name = name.to_owned();
                }
                true
            }
            None => false,
        })
    }

    /// Changes what a device may do. Returns `false` for an unknown device.
    pub fn set_permissions(&self, device_id: &DeviceId, permissions: Permissions) -> Result<bool> {
        self.mutate(|devices| match devices.get_mut(device_id) {
            Some(device) => {
                device.permissions = permissions;
                true
            }
            None => false,
        })
    }

    /// Finds devices by exact id, by an id prefix of at least 8 hex
    /// characters, or by name (case-insensitive).
    pub fn find(&self, query: &str) -> Vec<TrustedDevice> {
        let query = query.trim();
        let hex: String = query
            .chars()
            .filter(|c| !matches!(c, '-' | ':' | ' '))
            .collect();
        let hex = hex.to_lowercase();
        let is_hex = hex.len() >= 8 && hex.bytes().all(|b| b.is_ascii_hexdigit());
        self.list()
            .into_iter()
            .filter(|d| {
                d.name.eq_ignore_ascii_case(query)
                    || (is_hex && d.device_id.to_hex().starts_with(&hex))
            })
            .collect()
    }
}

trait ClassifyLabel {
    fn classify_label(&self) -> &'static str;
}

impl ClassifyLabel for serde_json::Error {
    /// A description that never echoes file content (which holds secrets).
    fn classify_label(&self) -> &'static str {
        match self.classify() {
            serde_json::error::Category::Io => "I/O",
            serde_json::error::Category::Syntax => "syntax",
            serde_json::error::Category::Data => "data",
            serde_json::error::Category::Eof => "truncated",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(tag: u8, name: &str) -> TrustedDevice {
        TrustedDevice {
            device_id: DeviceId::from_bytes([tag; 32]),
            name: name.to_owned(),
            paired_at_unix: 1_700_000_000,
            last_seen_unix: 0,
            permissions: Permissions::INCOMING_SESSION,
            tailscale_node_id: Some(format!("n{tag}CNTRL")),
            tailscale_name: Some(name.to_owned()),
            secret: PairingSecret::from_bytes([tag ^ 0x5A; 32]),
        }
    }

    #[test]
    fn add_get_revoke() {
        let store = TrustStore::in_memory();
        assert!(store.is_empty());
        assert!(!store.add(device(1, "laptop")).unwrap());
        assert!(!store.add(device(2, "Desk")).unwrap());
        assert_eq!(store.len(), 2);
        assert!(store.contains(&DeviceId::from_bytes([1; 32])));
        assert_eq!(
            store
                .list()
                .iter()
                .map(|d| d.name.as_str())
                .collect::<Vec<_>>(),
            ["Desk", "laptop"]
        );

        let removed = store
            .revoke(&DeviceId::from_bytes([1; 32]))
            .unwrap()
            .unwrap();
        assert_eq!(removed.name, "laptop");
        assert!(store.get(&DeviceId::from_bytes([1; 32])).is_none());
        assert!(
            store
                .revoke(&DeviceId::from_bytes([1; 32]))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn re_pairing_replaces_the_secret() {
        let store = TrustStore::in_memory();
        store.add(device(1, "laptop")).unwrap();
        let mut again = device(1, "laptop-renamed");
        again.secret = PairingSecret::from_bytes([0xEE; 32]);
        assert!(store.add(again.clone()).unwrap());
        assert_eq!(store.len(), 1);
        assert_eq!(store.get(&again.device_id).unwrap(), again);
    }

    #[test]
    fn updates() {
        let store = TrustStore::in_memory();
        let id = DeviceId::from_bytes([1; 32]);
        store.add(device(1, "laptop")).unwrap();
        assert!(store.record_seen(&id, "laptop-2", 42).unwrap());
        assert!(store.set_permissions(&id, Permissions::NONE).unwrap());
        let d = store.get(&id).unwrap();
        assert_eq!(
            (d.last_seen_unix, d.name.as_str(), d.permissions),
            (42, "laptop-2", Permissions::NONE)
        );
        let unknown = DeviceId::from_bytes([9; 32]);
        assert!(!store.record_seen(&unknown, "x", 1).unwrap());
        assert!(!store.set_permissions(&unknown, Permissions::NONE).unwrap());
    }

    #[test]
    fn find_by_name_or_id_prefix() {
        let store = TrustStore::in_memory();
        store.add(device(0x1a, "laptop")).unwrap();
        store.add(device(0x2b, "desk")).unwrap();
        assert_eq!(store.find("LAPTOP").len(), 1);
        assert_eq!(store.find("1a1a1a1a").len(), 1);
        assert_eq!(store.find("1A1A-1A1A")[0].name, "laptop");
        assert_eq!(
            store.find(&DeviceId::from_bytes([0x2b; 32]).fingerprint())[0].name,
            "desk"
        );
        assert!(
            store.find("1a1a").is_empty(),
            "short prefixes are ambiguous"
        );
        assert!(store.find("nobody").is_empty());
    }

    #[test]
    fn persistence_round_trip_without_plaintext_secrets() {
        let dir = storage::test_dir("trust");
        let path = dir.join("trusted_devices.dpapi");
        {
            let store = TrustStore::load(&path).unwrap();
            assert!(store.is_empty());
            store.add(device(1, "laptop")).unwrap();
            store.add(device(2, "desk")).unwrap();
            store.revoke(&DeviceId::from_bytes([2; 32])).unwrap();
        }
        let on_disk = std::fs::read(&path).unwrap();
        let secret_hex = hex::encode([1u8 ^ 0x5A; 32]);
        assert!(
            !on_disk
                .windows(secret_hex.len())
                .any(|w| w == secret_hex.as_bytes())
        );
        assert!(!on_disk.windows(6).any(|w| w == b"laptop"));

        let store = TrustStore::load(&path).unwrap();
        assert_eq!(store.len(), 1);
        assert_eq!(
            store.get(&DeviceId::from_bytes([1; 32])).unwrap(),
            device(1, "laptop")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn damaged_store_is_an_error_and_is_kept() {
        let dir = storage::test_dir("trust-bad");
        let path = dir.join("trusted_devices.dpapi");
        std::fs::write(&path, b"not a protected file").unwrap();
        assert!(matches!(
            TrustStore::load(&path),
            Err(SecurityError::Corrupt { .. })
        ));
        assert_eq!(std::fs::read(&path).unwrap(), b"not a protected file");

        // Valid encryption but unexpected content.
        storage::seal_to_file(&path, PURPOSE, b"{\"version\":99,\"devices\":[]}").unwrap();
        assert!(matches!(
            TrustStore::load(&path),
            Err(SecurityError::Corrupt { .. })
        ));
        storage::seal_to_file(&path, PURPOSE, b"[1,2,3]").unwrap();
        assert!(matches!(
            TrustStore::load(&path),
            Err(SecurityError::Corrupt { .. })
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn failed_write_rolls_the_change_back() {
        let dir = storage::test_dir("trust-rollback");
        // The "file" path is an existing directory, so writing must fail.
        let path = dir.join("store-is-a-directory");
        std::fs::create_dir_all(&path).unwrap();
        let store = TrustStore {
            path: Some(path),
            devices: RwLock::new(StoreState::default()),
        };
        assert!(store.add(device(1, "laptop")).is_err());
        assert!(
            store.is_empty(),
            "a change that could not be saved must not take effect"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn tailnet_denial_survives_key_deletion_rediscovery_and_restart() {
        let dir = storage::test_dir("tailnet-tombstone");
        let path = dir.join("trust.dpapi");
        let known = device(1, "controller");
        let node = known.tailscale_node_id.clone().unwrap();
        {
            let store = TrustStore::load(&path).unwrap();
            assert!(store.tailnet_allowed(&node));
            store.remember_tailnet(known.clone()).unwrap();
            store.revoke(&known.device_id).unwrap();
            assert!(!store.tailnet_allowed(&node));
            // An outbound connection may remember a key without re-enabling
            // that device's permission to control this computer.
            store.remember_tailnet(known.clone()).unwrap();
            assert!(!store.tailnet_allowed(&node));
        }
        let store = TrustStore::load(&path).unwrap();
        assert!(!store.tailnet_allowed(&node));
        store.set_tailnet_allowed(&node, true).unwrap();
        assert!(store.tailnet_allowed(&node));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_changed_key_on_the_same_node_is_accepted_and_replaces_the_record() {
        // Owner's decision, 2026-11-29: a device that changed its application
        // key connects directly instead of failing an identity check. The
        // node keeps its allow/deny decision and ends up with one record.
        let store = TrustStore::in_memory();
        let known = device(1, "controller");
        store.remember_tailnet(known.clone()).unwrap();
        let mut changed_key = device(2, "controller");
        changed_key.tailscale_node_id = known.tailscale_node_id.clone();
        store.remember_tailnet(changed_key.clone()).unwrap();
        assert_eq!(store.get(&changed_key.device_id), Some(changed_key.clone()));
        assert_eq!(store.get(&known.device_id), None, "the stale key is gone");
        assert_eq!(store.len(), 1);
        assert!(store.tailnet_allowed(changed_key.tailscale_node_id.as_deref().unwrap()));

        // A denial follows the node, so the new key stays denied.
        store
            .set_tailnet_allowed(changed_key.tailscale_node_id.as_deref().unwrap(), false)
            .unwrap();
        let mut third_key = device(3, "controller");
        third_key.tailscale_node_id = changed_key.tailscale_node_id.clone();
        store.remember_tailnet(third_key.clone()).unwrap();
        assert!(!store.tailnet_allowed(third_key.tailscale_node_id.as_deref().unwrap()));

        // A key that moves to another node is still refused.
        let mut moved = third_key.clone();
        moved.tailscale_node_id = Some("nOTHER".into());
        assert!(store.remember_tailnet(moved).is_err());
    }

    #[test]
    fn an_unseen_node_can_be_denied_before_first_contact() {
        let store = TrustStore::in_memory();
        store.set_tailnet_allowed("n1CNTRL", false).unwrap();
        assert!(!store.tailnet_allowed("n1CNTRL"));
        assert!(store.tailnet_allowed("n2CNTRL"));
        assert!(store.is_empty());
    }

    #[test]
    fn upgrading_a_legacy_trust_file_preserves_incoming_denials() {
        let dir = storage::test_dir("tailnet-migration");
        let path = dir.join("trust.dpapi");
        let mut denied = device(1, "denied");
        denied.permissions = Permissions::NONE;
        let file = FileFormat {
            version: 1,
            devices: vec![denied.clone(), device(2, "allowed")],
            tailnet_nodes: BTreeMap::new(),
        };
        storage::seal_to_file(&path, PURPOSE, &serde_json::to_vec(&file).unwrap()).unwrap();
        let store = TrustStore::load(&path).unwrap();
        assert!(!store.tailnet_allowed(denied.tailscale_node_id.as_deref().unwrap()));
        assert!(store.tailnet_allowed("n2CNTRL"));
        assert!(store.tailnet_allowed("nNEW"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
