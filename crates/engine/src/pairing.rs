//! Device pairing: the engine's half of `docs/plans/2026-12-02-device-pairing.md`.
//!
//! A device is identified by its own Ed25519/X25519 key pair (never an account).
//! Pairing it with another device puts both in a **group**; the group's
//! symmetric key is generated on a device, wrapped to each member's X25519
//! key, and carried by the relay as ciphertext only.
//!
//! What lives here:
//!
//! - [`Pairing`] — the device identity (from `zeron-client`'s `pairing` module,
//!   the same code the mobile SDK uses), the persisted group, and the
//!   `/pair/*` calls the RPC layer exposes.
//! - The one rule the relay cannot enforce: **keys are generated here** and
//!   handed to the relay already wrapped. Approving a claim or revoking a
//!   device mints a fresh key and delivers it to every remaining member.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use zeron_client::pairing::{
    Approval, DeviceIdentity, GroupKey, GroupMember, KeyDelivery, PairingCode, PairingError, PendingClaim,
    WrappedKey, RELAY_AUDIENCE, RELAY_JWT_TTL_SECS,
};

use crate::EngineError;

/// The pairing state file (`{data_dir}/pairing.json`, mode 0600). It holds the
/// group id and the group key — key material, hence the permissions.
pub const PAIRING_FILE: &str = "pairing.json";

/// The file this device's own name is kept in, next to its identity: the
/// name the relay and the other devices see.
const NAME_FILE: &str = "device-name";

/// How long a device's name may be.
const NAME_LEN: usize = 64;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

/// What this device knows about its pairing, safe to show in a UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingStatus {
    pub device_id: String,
    /// `None` until a pairing (or a claim approved elsewhere) puts this device
    /// in a group.
    pub group_id: Option<String>,
    pub paired: bool,
    pub name: String,
    pub relay_url: String,
}

/// A pairing code this device minted, plus when it stops working.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingCodeView {
    pub code: String,
    pub code_id: String,
    /// The group the code proposes.
    pub group_id: String,
    pub expires_at: i64,
    /// The code as a picture to scan (an SVG document): a pairing code is far
    /// too long to read out, and the words are still there to copy.
    pub qr_svg: String,
}

/// A claim this device presented to another device's code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimView {
    pub claim_id: String,
    /// The group the code proposed (`None` if the relay did not say).
    pub group_id: Option<String>,
    pub expires_at: i64,
}

/// A claim waiting on this device's decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingView {
    pub claim_id: String,
    pub device_id: String,
    pub name: Option<String>,
    pub group_id: Option<String>,
    pub created_at: i64,
    pub expires_at: i64,
    /// Whether the joiner brought a wrapped key (i.e. it already had a group).
    pub has_wrapped_key: bool,
}

/// A device sharing a group with this one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerView {
    pub device_id: String,
    pub name: Option<String>,
    pub last_seen: Option<i64>,
}

/// The answer to an approval: the surviving group and the members it keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalView {
    pub group_id: String,
    pub members: Vec<PeerView>,
    /// Wrapped keys handed to other members (this device keeps its own key).
    pub delivered: usize,
}

/// The answer to a revocation: who was removed and who was re-keyed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RevocationView {
    pub revoked: String,
    pub group_ids: Vec<String>,
    pub delivered: usize,
}

/// Persisted: the group this device is in and its key.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairingFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group_id: Option<String>,
    /// Hex of the 32-byte group key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group_key: Option<String>,
}

/// The engine's pairing service. One per [`crate::Auth`]; cheap to clone by `Arc`.
pub struct Pairing {
    device: DeviceIdentity,
    relay_url: String,
    /// The name other devices see: the one the user set, else this
    /// machine's name.
    name: Mutex<String>,
    path: PathBuf,
    state: Mutex<PairingFile>,
    /// The group a legacy account tree was moved to
    /// ([`crate::profile::migrate_legacy_orgs`]): a first code proposes it, so
    /// the data this installation already has joins the group it pairs.
    legacy_group: Option<String>,
    /// Injectable for tests; wall clock otherwise.
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl std::fmt::Debug for Pairing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pairing")
            .field("device_id", &self.device_id())
            .field("group_id", &self.group_id())
            .finish_non_exhaustive()
    }
}

/// The pairing state as the sync layer's key source.
///
/// The group key is read fresh at every use, so an approval (a new key for
/// the group) or a revocation (a new key for the survivors) takes effect at
/// once — no restart, no stale ciphertext.
#[derive(Debug, Clone, Default)]
pub struct PairingKeySource {
    pairing: Option<Arc<Pairing>>,
}

impl PairingKeySource {
    /// The source for this device's pairing service (none = unpaired).
    pub fn new(pairing: Option<Arc<Pairing>>) -> Self {
        Self { pairing }
    }
}

impl zeron_sync::cipher::GroupKeySource for PairingKeySource {
    fn group_key(&self) -> Option<[u8; 32]> {
        self.pairing
            .as_ref()
            .and_then(|pairing| pairing.group_key())
            .map(|key| *key.as_bytes())
    }

    /// A device in a group without a key must fail loudly: it cannot seal
    /// anything, and it must not fall back to sending in the clear.
    fn in_group(&self) -> bool {
        self.pairing
            .as_ref()
            .and_then(|pairing| pairing.group_id())
            .is_some()
    }
}

impl Pairing {
    /// Load this device's identity and group from `data_dir`, creating the
    /// identity on first run (mode 0600).
    pub fn load(data_dir: &Path, relay_url: &str) -> Result<Self, PairingError> {
        let device = DeviceIdentity::load_or_create(data_dir)?;
        let path = data_dir.join(PAIRING_FILE);
        let state = read_state(&path)?;
        // Migration (`docs/plans/2026-12-02-device-pairing.md`): an
        // installation that signed in before has its data in `orgs/`; move it
        // to the group tree once, and let the first code propose that group.
        let legacy_group = if state.group_id.is_none() {
            match crate::profile::migrate_legacy_orgs(data_dir, device.device_id()) {
                Ok(group) => group,
                Err(error) => {
                    tracing::warn!(error = %error, "could not move legacy organizations");
                    None
                }
            }
        } else {
            None
        };
        Ok(Self {
            device,
            relay_url: relay_url.trim_end_matches('/').to_owned(),
            name: Mutex::new(kept_name(data_dir)),
            path,
            state: Mutex::new(state),
            legacy_group,
            now: Arc::new(now_secs),
        })
    }

    /// Same as [`Pairing::load`], with a pinned clock (tests).
    pub fn with_clock(
        data_dir: &Path,
        relay_url: &str,
        now: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Result<Self, PairingError> {
        let mut pairing = Self::load(data_dir, relay_url)?;
        pairing.now = now;
        Ok(pairing)
    }

    pub fn device_id(&self) -> &str {
        self.device.device_id()
    }

    pub fn name(&self) -> String {
        lock(&self.name).clone()
    }

    /// The name this device goes by, as the user set it: kept in the data
    /// dir (`device-name`), so it outlives the app, and pushed to the relay,
    /// which is where the group's other devices read it from.
    pub async fn set_name(&self, name: &str) -> Result<String, PairingError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(PairingError::Rejected("a device needs a name".into()));
        }
        if name.len() > NAME_LEN {
            return Err(PairingError::Rejected(format!(
                "a device's name is at most {NAME_LEN} characters"
            )));
        }
        if name.chars().any(char::is_control) {
            return Err(PairingError::Rejected(
                "a device's name cannot hold control characters".into(),
            ));
        }
        // The relay keeps the name it shows for a device: a rename that stops
        // here would leave the group's other devices with the old one.
        if self.group_id().is_some() {
            zeron_client::pairing::set_name(&self.relay_url, &self.device, name).await?;
        }
        let path = self.path.with_file_name(NAME_FILE);
        std::fs::write(&path, format!("{name}\n"))
            .map_err(|error| PairingError::Rejected(format!("could not keep the name: {error}")))?;
        set_private(&path);
        *lock(&self.name) = name.to_owned();
        Ok(name.to_owned())
    }

    pub fn relay_url(&self) -> &str {
        &self.relay_url
    }

    pub fn group_id(&self) -> Option<String> {
        lock(&self.state).group_id.clone()
    }

    /// The group key, for the sync encryption layer. Never leaves this process.
    pub fn group_key(&self) -> Option<GroupKey> {
        lock(&self.state)
            .group_key
            .as_deref()
            .and_then(|hex| hex32(hex).ok())
            .map(GroupKey::from_bytes)
    }

    pub fn status(&self) -> PairingStatus {
        let state = lock(&self.state);
        PairingStatus {
            device_id: self.device_id().to_owned(),
            paired: state.group_id.is_some(),
            group_id: state.group_id.clone(),
            name: self.name(),
            relay_url: self.relay_url.clone(),
        }
    }

    /// A fresh short-lived bearer for the relay (no refresh token, no session).
    pub fn relay_jwt(&self) -> String {
        self.device.relay_jwt(RELAY_AUDIENCE, (self.now)())
    }

    /// This bearer's expiry, for clients that cache it.
    pub fn relay_jwt_expiry(&self) -> i64 {
        (self.now)() + RELAY_JWT_TTL_SECS
    }

    // -- pairing operations ------------------------------------------------

    /// Mint a code for this device's group (or a fresh candidate group id).
    ///
    /// The group key is **not** generated here: it is minted when a claim is
    /// approved, so a code that nobody uses leaves nothing behind.
    pub fn new_code(&self) -> Result<PairingCodeView, PairingError> {
        let group_id = match self.group_id() {
            Some(id) => id,
            None => self.legacy_group.clone().unwrap_or_else(random_group_id),
        };
        let code = self.device.new_code(&group_id, (self.now)())?;
        Ok(PairingCodeView {
            code: code.encode(),
            code_id: code.code_id(),
            group_id: code.group_id_hex(),
            expires_at: code.expires_at,
            qr_svg: code.qr_svg(),
        })
    }

    /// Present another device's code.
    ///
    /// The code is verified locally first (signature, identity, expiry), so a
    /// forged code never reaches the relay. If this device already has a group
    /// key it wraps it to the code owner, which is how two existing groups
    /// exchange keys; the joiner's own group id travels in the code.
    pub async fn claim(&self, code_text: &str) -> Result<ClaimView, PairingError> {
        let code = PairingCode::decode(code_text)?;
        code.verify((self.now)())?;
        if code.device_id_hex() == self.device_id() {
            return Err(PairingError::Rejected(
                "this is this device's own code".into(),
            ));
        }
        let wrapped = match (self.group_key(), self.group_id()) {
            (Some(key), Some(_)) => Some(key.wrap_to(&code.kex_pub)?),
            _ => None,
        };
        let receipt = zeron_client::pairing::claim(
            &self.relay_url,
            &code,
            &self.device,
            wrapped.as_ref(),
            Some(&self.name()),
        )
        .await?;
        Ok(ClaimView {
            claim_id: receipt.claim_id,
            group_id: Some(code.group_id_hex()),
            expires_at: receipt.expires_at,
        })
    }

    /// Claims waiting on this device's approval.
    pub async fn pending(&self) -> Result<Vec<PendingView>, PairingError> {
        let claims: Vec<PendingClaim> =
            match zeron_client::pairing::pending(&self.relay_url, &self.device).await {
                Ok(claims) => claims,
                Err(error) if relay_forgets(&error) => return Ok(Vec::new()),
                Err(error) => return Err(error),
            };
        Ok(claims
            .into_iter()
            .map(|claim| PendingView {
                claim_id: claim.claim_id,
                device_id: claim.device_id,
                name: claim.name,
                group_id: claim.group_id,
                created_at: claim.created_at,
                expires_at: claim.expires_at,
                has_wrapped_key: claim.wrapped_key.is_some(),
            })
            .collect())
    }

    /// Approve a claim: the relay records membership, then this device mints a
    /// fresh group key and wraps it to every member.
    ///
    /// A device with no group yet joins the group the claim's code proposed
    /// (a legacy installation's first code names the group its old data moved
    /// to), rather than opening an unrelated one.
    pub async fn approve(&self, claim_id: &str) -> Result<ApprovalView, PairingError> {
        let requested = match self.group_id() {
            Some(id) => id,
            None => self
                .pending()
                .await?
                .into_iter()
                .find(|claim| claim.claim_id == claim_id)
                .and_then(|claim| claim.group_id)
                .unwrap_or_else(random_group_id),
        };
        let approval = zeron_client::pairing::approve(
            &self.relay_url,
            &self.device,
            claim_id,
            &requested,
            Some(&self.name()),
        )
        .await?;
        let key = GroupKey::random();
        self.adopt(&approval.group_id, &key)?;
        let delivered = self.deliver(&approval.group_id, &key, &approval.members).await?;
        Ok(ApprovalView {
            group_id: approval.group_id,
            members: approval
                .members
                .into_iter()
                .map(|member| PeerView {
                    device_id: member.device_id,
                    name: member.name,
                    last_seen: None,
                })
                .collect(),
            delivered,
        })
    }

    /// Reject a claim without granting membership.
    pub async fn reject(&self, claim_id: &str) -> Result<(), PairingError> {
        zeron_client::pairing::reject(&self.relay_url, &self.device, claim_id).await
    }

    /// Every device sharing a group with this one.
    pub async fn peers(&self) -> Result<Vec<PeerView>, PairingError> {
        let view = match zeron_client::pairing::peers(&self.relay_url, &self.device).await {
            Ok(view) => view,
            Err(error) if relay_forgets(&error) => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        Ok(view
            .peers
            .into_iter()
            .map(|peer| PeerView {
                device_id: peer.device_id,
                name: peer.name,
                last_seen: peer.last_seen,
            })
            .collect())
    }

    /// Remove a device from every shared group, then mint and deliver a new
    /// group key to everyone who remains.
    pub async fn revoke(&self, target: &str) -> Result<RevocationView, PairingError> {
        let revocation = zeron_client::pairing::revoke(&self.relay_url, &self.device, target).await?;
        let mut delivered = 0;
        if let Some(group_id) = self.group_id().filter(|id| revocation.group_ids.contains(id)) {
            let key = GroupKey::random();
            self.adopt(&group_id, &key)?;
            delivered = self.deliver(&group_id, &key, &revocation.members).await?;
        }
        Ok(RevocationView {
            revoked: revocation.revoked,
            group_ids: revocation.group_ids,
            delivered,
        })
    }

    /// Collect what the relay holds for this device: wrapped keys first (they
    /// name the surviving group), then membership.
    ///
    /// This is how a joiner learns its claim was approved: the owner's approve
    /// delivered a key, and the group id travels with it. Cheap once paired:
    /// returns immediately without touching the network.
    pub async fn sync(&self) -> Result<PairingStatus, PairingError> {
        if self.group_id().is_some() && self.group_key().is_some() {
            return Ok(self.status());
        }
        let deliveries = match zeron_client::pairing::fetch_keys(&self.relay_url, &self.device).await {
            Ok(deliveries) => deliveries,
            Err(error) if relay_forgets(&error) => return Ok(self.status()),
            Err(error) => return Err(error),
        };
        for delivery in deliveries {
            if let Some(key) = self.unwrap_delivery(&delivery) {
                self.adopt(&delivery.group_id, &key)?;
                return Ok(self.status());
            }
        }
        if self.group_id().is_none() {
            let view = match zeron_client::pairing::peers(&self.relay_url, &self.device).await {
                Ok(view) => view,
                Err(error) if relay_forgets(&error) => return Ok(self.status()),
                Err(error) => return Err(error),
            };
            if let Some(group) = view.groups.first() {
                let mut state = lock(&self.state);
                state.group_id = Some(group.clone());
                drop(state);
                self.persist()?;
            }
        }
        Ok(self.status())
    }

    /// Leave the group on this device: forget the key and the membership.
    ///
    /// The identity stays, so re-pairing does not orphan local data.
    pub fn unpair(&self) -> Result<(), PairingError> {
        {
            let mut state = lock(&self.state);
            state.group_id = None;
            state.group_key = None;
        }
        self.persist()
    }

    // -- internals --------------------------------------------------------

    fn adopt(&self, group_id: &str, key: &GroupKey) -> Result<(), PairingError> {
        {
            let mut state = lock(&self.state);
            state.group_id = Some(group_id.to_owned());
            state.group_key = Some(hex_encode(key.as_bytes()));
        }
        self.persist()
    }

    fn unwrap_delivery(&self, delivery: &KeyDelivery) -> Option<GroupKey> {
        delivery.wrapped_key.unwrap_with(&self.device).ok()
    }

    async fn deliver(
        &self,
        group_id: &str,
        key: &GroupKey,
        members: &[GroupMember],
    ) -> Result<usize, PairingError> {
        let mut deliveries = Vec::new();
        for member in members {
            if member.device_id == self.device_id() {
                continue;
            }
            let Ok(kex_pub) = hex32(&member.kex_pub) else {
                continue;
            };
            deliveries.push((member.device_id.clone(), key.wrap_to(&kex_pub)?));
        }
        if deliveries.is_empty() {
            return Ok(0);
        }
        zeron_client::pairing::deliver_keys(&self.relay_url, &self.device, group_id, &deliveries)
            .await?;
        Ok(deliveries.len())
    }

    fn persist(&self) -> Result<(), PairingError> {
        let bytes = serde_json::to_vec_pretty(&*lock(&self.state))
            .map_err(|err| PairingError::Io(format!("serialize pairing state: {err}")))?;
        write_private(&self.path, &bytes)
    }

    /// This device's identity (tests wrap keys to it).
    #[cfg(test)]
    pub(crate) fn device(&self) -> &DeviceIdentity {
        &self.device
    }
}

/// Read the pairing file; a missing one is an unpaired device.
fn read_state(path: &Path) -> Result<PairingFile, PairingError> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|err| PairingError::Io(format!("parse {}: {err}", path.display()))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(PairingFile::default()),
        Err(err) => Err(PairingError::Io(format!("read {}: {err}", path.display()))),
    }
}

/// Publish a file atomically, readable only by its owner (0600 on Unix).
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), PairingError> {
    let dir = path
        .parent()
        .ok_or_else(|| PairingError::Io(format!("{} has no parent", path.display())))?;
    std::fs::create_dir_all(dir).map_err(|err| PairingError::Io(err.to_string()))?;
    let temp = dir.join(format!(
        ".{}.tmp-{}-{}",
        path.file_name().and_then(|name| name.to_str()).unwrap_or(PAIRING_FILE),
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let result = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)?;
        Ok(())
    })();
    if let Err(err) = result {
        let _ = std::fs::remove_file(&temp);
        return Err(PairingError::Io(format!("write {}: {err}", path.display())));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn random_group_id() -> String {
    // 128 random bits, the relay's 32-hex group id shape.
    uuid::Uuid::new_v4().simple().to_string()
}

/// The relay does not know this device yet.
///
/// A device reaches the relay's tables through a pairing exchange (the claim
/// publishes both sides' keys), so a device that has not paired yet is
/// unknown to the relay. That is not a failure: the device answers from what
/// it knows locally — nothing — instead of refusing to say so.
fn relay_forgets(error: &PairingError) -> bool {
    matches!(
        error,
        PairingError::Relay { status: 401, body } if body.contains("unknown device")
    )
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn hex32(text: &str) -> Result<[u8; 32], PairingError> {
    let bytes = hex_decode(text)?;
    <[u8; 32]>::try_from(bytes.as_slice())
        .map_err(|_| PairingError::Malformed(format!("expected 32 bytes, got {}", bytes.len())))
}

fn hex_decode(text: &str) -> Result<Vec<u8>, PairingError> {
    if text.len() % 2 != 0 {
        return Err(PairingError::Malformed("odd hex length".into()));
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    for pair in text.as_bytes().chunks(2) {
        let high = hex_digit(pair[0])?;
        let low = hex_digit(pair[1])?;
        out.push((high << 4) | low);
    }
    Ok(out)
}

fn hex_digit(byte: u8) -> Result<u8, PairingError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(PairingError::Malformed("hex digit".into())),
    }
}

/// The name this device goes by: the one the user set (kept in the data
/// dir), else this machine's name.
fn kept_name(data_dir: &std::path::Path) -> String {
    std::fs::read_to_string(data_dir.join(NAME_FILE))
        .ok()
        .map(|raw| raw.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(device_name)
}

/// A file only this user reads.
fn set_private(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
}

/// This machine's name, shown to peers.
fn device_name() -> String {
    gethostname::gethostname()
        .to_string_lossy()
        .trim()
        .to_string()
        .split('.')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("Zeron")
        .to_owned()
}

/// Pairing failures as engine errors.
pub fn engine_error(err: PairingError) -> EngineError {
    EngineError::Other(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Debug)]
    struct Recorded {
        method: String,
        path: String,
        body: String,
    }

    fn find(buf: &[u8], needle: &[u8]) -> Option<usize> {
        buf.windows(needle.len()).position(|window| window == needle)
    }

    /// A throwaway relay: routes by path, records what was sent.
    async fn mock_relay(
        routes: Vec<(String, u16, String)>,
    ) -> (String, Arc<Mutex<Vec<Recorded>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let log = recorded.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let log = log.clone();
                let routes = routes.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let mut head_end = None;
                    let (mut method, mut path, mut content_length) =
                        (String::new(), String::new(), 0usize);
                    while head_end.is_none() {
                        match socket.read(&mut chunk).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                        if let Some(pos) = find(&buf, b"\r\n\r\n") {
                            head_end = Some(pos + 4);
                            let head = String::from_utf8_lossy(&buf[..pos]).into_owned();
                            let mut lines = head.split("\r\n");
                            let mut request = lines.next().unwrap_or_default().split_whitespace();
                            method = request.next().unwrap_or_default().to_owned();
                            path = request.next().unwrap_or_default().to_owned();
                            for line in lines {
                                let Some((key, value)) = line.split_once(':') else {
                                    continue;
                                };
                                if key.trim().eq_ignore_ascii_case("content-length") {
                                    content_length = value.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                    }
                    let head_end = head_end.unwrap_or(buf.len());
                    while buf.len() < head_end + content_length {
                        match socket.read(&mut chunk).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let end = (head_end + content_length).min(buf.len());
                    let body = String::from_utf8_lossy(&buf[head_end.min(end)..end]).into_owned();
                    log.lock().unwrap().push(Recorded {
                        method,
                        path: path.clone(),
                        body,
                    });
                    let (status, reply) = routes
                        .iter()
                        .find(|(route, _, _)| route == &path)
                        .map(|(_, status, body)| (*status, body.clone()))
                        .unwrap_or((404, r#"{"error":"no route"}"#.to_owned()));
                    let response = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                });
            }
        });
        (url, recorded)
    }

    fn pairing(dir: &Path, relay: &str, now: i64) -> Pairing {
        Pairing::with_clock(dir, relay, Arc::new(move || now)).unwrap()
    }

    #[test]
    fn the_sync_key_source_follows_the_pairing_state() {
        let dir = tempfile::tempdir().unwrap();
        let pairing = Arc::new(pairing(dir.path(), "http://127.0.0.1:1", 1_700_000_000));
        let source = PairingKeySource::new(Some(pairing.clone()));
        assert_eq!(
            zeron_sync::cipher::GroupKeySource::group_key(&source),
            None,
            "an unpaired device has no key to seal with"
        );
        let key = GroupKey::random();
        pairing.adopt(&"aa".repeat(16), &key).unwrap();
        assert_eq!(
            zeron_sync::cipher::GroupKeySource::group_key(&source),
            Some(*key.as_bytes()),
            "the group's key is what the sync layer seals with"
        );
    }

    #[test]
    fn a_code_names_this_device_and_a_group_but_creates_no_key() {
        let dir = tempfile::tempdir().unwrap();
        let pairing = pairing(dir.path(), "http://127.0.0.1:1", 1_700_000_000);
        let view = pairing.new_code().unwrap();
        let code = PairingCode::decode(&view.code).unwrap();
        code.verify(1_700_000_000).unwrap();
        assert_eq!(code.device_id_hex(), pairing.device_id());
        assert_eq!(view.group_id, code.group_id_hex());
        assert_eq!(view.group_id.len(), 32);
        assert_eq!(view.expires_at, 1_700_000_600);
        assert_eq!(pairing.group_id(), None, "a code alone creates no group");
        assert!(pairing.group_key().is_none());
        assert_eq!(view.code_id, code.code_id());
    }

    #[test]
    fn a_first_code_proposes_the_group_a_legacy_org_moved_to() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("orgs/acme/user-1");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("chats.sqlite3"), b"rows").unwrap();
        let pairing = pairing(dir.path(), "http://127.0.0.1:1", 1_700_000_000);
        let group = crate::profile::legacy_group_id("acme");
        let view = pairing.new_code().unwrap();
        assert_eq!(view.group_id, group, "the code proposes the migrated group");
        assert!(
            dir.path()
                .join("groups")
                .join(&group)
                .join(pairing.device_id())
                .join("chats.sqlite3")
                .is_file()
        );
        // Another code before approval proposes that same group, not a new one.
        assert_eq!(pairing.new_code().unwrap().group_id, group);
    }

    #[test]
    fn the_state_file_is_owner_only_and_survives_a_reload() {
        let dir = tempfile::tempdir().unwrap();
        {
            let pairing = pairing(dir.path(), "http://127.0.0.1:1", 1_700_000_000);
            pairing.adopt("aa".repeat(16).as_str(), &GroupKey::random()).unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(PAIRING_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        let reloaded = Pairing::load(dir.path(), "http://127.0.0.1:1").unwrap();
        assert_eq!(reloaded.group_id().as_deref(), Some("aa".repeat(16).as_str()));
        assert!(reloaded.group_key().is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn approving_mints_a_key_and_delivers_it_to_the_joiner() {
        let dir = tempfile::tempdir().unwrap();
        let joiner = DeviceIdentity::generate();
        let group = "bb".repeat(16);
        let (relay, recorded) = mock_relay(vec![
            (
                "/pair/pending".into(),
                200,
                format!(
                    r#"{{"claims":[{{"claimId":"c1","deviceId":"{other}","signPub":"{sign}","kexPub":"{kex}","groupId":"{group}","createdAt":1,"expiresAt":4102444800}}]}}"#,
                    other = joiner.device_id(),
                    sign = hex_encode(&joiner.sign_pub()),
                    kex = hex_encode(&joiner.kex_pub()),
                ),
            ),
            (
                "/pair/approve".into(),
                200,
                format!(
                    r#"{{"groupId":"{group}","groupIds":["{group}"],"members":[
                        {{"deviceId":"me","kexPub":"{me}"}},
                        {{"deviceId":"{other}","kexPub":"{theirs}","name":"Pixel"}}]}}"#,
                    me = "00".repeat(32),
                    other = joiner.device_id(),
                    theirs = hex_encode(&joiner.kex_pub()),
                ),
            ),
            ("/pair/key".into(), 204, String::new()),
        ])
        .await;
        let pairing = pairing(dir.path(), &relay, 1_700_000_000);
        let approval = pairing.approve("c1").await.unwrap();
        assert_eq!(approval.group_id, group);
        assert_eq!(approval.delivered, 2, "one for the unnamed peer, one for the joiner");
        assert_eq!(pairing.group_id().as_deref(), Some(group.as_str()));
        assert!(pairing.group_key().is_some(), "the approving device keeps its key");

        let sent = recorded.lock().unwrap();
        assert_eq!(sent.len(), 3, "the claim is read, approved, then its key delivered");
        assert_eq!((sent[0].method.as_str(), sent[0].path.as_str()), ("GET", "/pair/pending"));
        assert_eq!((sent[1].method.as_str(), sent[1].path.as_str()), ("POST", "/pair/approve"));
        assert_eq!((sent[2].method.as_str(), sent[2].path.as_str()), ("POST", "/pair/key"));
        let approve_body: serde_json::Value = serde_json::from_str(&sent[1].body).unwrap();
        assert_eq!(approve_body["claim_id"], "c1");
        assert_eq!(
            approve_body["group_id"], group,
            "the approving device joins the group the code proposed"
        );
        let key_body: serde_json::Value = serde_json::from_str(&sent[2].body).unwrap();
        assert_eq!(key_body["group_id"], group);
        let deliveries = key_body["deliveries"].as_array().unwrap();
        assert_eq!(deliveries.len(), 2);
        // The joiner's delivery really unwraps to the approving device's key.
        let wrapped = &deliveries[1]["wrapped_key"];
        let wrapped: WrappedKey = serde_json::from_value(wrapped.clone()).unwrap();
        let unwrapped = wrapped.unwrap_with(&joiner).unwrap();
        assert_eq!(unwrapped.as_bytes(), pairing.group_key().unwrap().as_bytes());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_joiner_adopts_the_group_from_a_delivered_key() {
        let dir = tempfile::tempdir().unwrap();
        let probe = pairing(dir.path(), "http://127.0.0.1:1", 1_700_000_000);
        let group = "cc".repeat(16);
        let key = GroupKey::random();
        let wrapped = key.wrap_to(&probe.device().kex_pub()).unwrap();
        let (relay, _recorded) = mock_relay(vec![(
            "/pair/keys".into(),
            200,
            format!(
                r#"{{"deliveries":[{{"groupId":"{group}","wrappedKey":{},"createdAt":1}}]}}"#,
                serde_json::to_string(&wrapped).unwrap()
            ),
        )])
        .await;
        let pairing = pairing(dir.path(), &relay, 1_700_000_000);
        let status = pairing.sync().await.unwrap();
        assert!(status.paired);
        assert_eq!(status.group_id.as_deref(), Some(group.as_str()));
        assert_eq!(
            pairing.group_key().unwrap().as_bytes(),
            key.as_bytes(),
            "the delivered key opens the group"
        );
        // Once paired, a status check needs no network at all.
        assert!(pairing.sync().await.unwrap().paired);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn revoking_re_keys_everyone_who_remains() {
        let dir = tempfile::tempdir().unwrap();
        let remaining = DeviceIdentity::generate();
        let group = "dd".repeat(16);
        let (relay, recorded) = mock_relay(vec![
            (
                "/pair/revoke".into(),
                200,
                format!(
                    r#"{{"revoked":"gone","groupIds":["{group}"],"members":[
                        {{"deviceId":"{left}","kexPub":"{kex}"}}]}}"#,
                    left = remaining.device_id(),
                    kex = hex_encode(&remaining.kex_pub()),
                ),
            ),
            ("/pair/key".into(), 204, String::new()),
        ])
        .await;
        let pairing = pairing(dir.path(), &relay, 1_700_000_000);
        pairing.adopt(&group, &GroupKey::random()).unwrap();
        let before = pairing.group_key().unwrap().as_bytes().to_vec();

        let revocation = pairing.revoke("gone").await.unwrap();
        assert_eq!(revocation.revoked, "gone");
        assert_eq!(revocation.delivered, 1);
        assert_ne!(
            pairing.group_key().unwrap().as_bytes(),
            before.as_slice(),
            "revocation rotates the group key"
        );
        let sent = recorded.lock().unwrap();
        let key_body: serde_json::Value = serde_json::from_str(&sent[1].body).unwrap();
        let wrapped: WrappedKey =
            serde_json::from_value(key_body["deliveries"][0]["wrapped_key"].clone()).unwrap();
        assert_eq!(
            wrapped.unwrap_with(&remaining).unwrap().as_bytes(),
            pairing.group_key().unwrap().as_bytes()
        );
    }

    #[test]
    fn unpairing_forgets_the_group_but_keeps_the_identity() {
        let dir = tempfile::tempdir().unwrap();
        let pairing = pairing(dir.path(), "http://127.0.0.1:1", 1_700_000_000);
        let device = pairing.device_id().to_owned();
        pairing.adopt(&"ee".repeat(16), &GroupKey::random()).unwrap();
        pairing.unpair().unwrap();
        assert_eq!(pairing.status().device_id, device);
        assert_eq!(pairing.group_id(), None);
        assert!(pairing.group_key().is_none());
        let reloaded = Pairing::load(dir.path(), "http://127.0.0.1:1").unwrap();
        assert_eq!(reloaded.device_id(), device, "the key pair is the identity");
    }

    /// A device the relay has never seen (it reaches the relay's tables
    /// through a pairing exchange) must still answer: it says what it knows
    /// locally — nothing — instead of failing, or Settings hides the pairing
    /// section and the device can never start pairing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_the_relay_does_not_know_answers_from_its_own_state() {
        let dir = tempfile::tempdir().unwrap();
        let unknown = r#"{"error":"unknown device"}"#.to_owned();
        let (relay, _recorded) = mock_relay(vec![
            ("/pair/keys".into(), 401, unknown.clone()),
            ("/pair/peers".into(), 401, unknown.clone()),
            ("/pair/pending".into(), 401, unknown),
        ])
        .await;
        let pairing = pairing(dir.path(), &relay, 1_700_000_000);
        let status = pairing.sync().await.unwrap();
        assert!(!status.paired);
        assert!(status.group_id.is_none());
        assert!(pairing.pending().await.unwrap().is_empty());
        assert!(pairing.peers().await.unwrap().is_empty());
    }
}
