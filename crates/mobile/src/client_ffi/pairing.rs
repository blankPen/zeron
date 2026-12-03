//! Pairing for the mobile apps (`docs/plans/2026-12-02-device-pairing.md`).
//!
//! A phone has no account: it holds a device identity (`device.json`, mode
//! 0600), shows a pairing code the other device types in, and joins the
//! group the code names. The relay never holds a key — the group's key is
//! minted by the device that approves the claim and wrapped to every member.
//!
//! The state the platform keeps is the same file the desktop engine writes
//! (`pairing.json`: the group and its key), so a device that moves between
//! the two keeps its place in the group.

use std::path::{Path, PathBuf};

use rand_core::RngCore;
use zeron_client as zc;

use super::on_runtime;
use super::types::{CoreError, CoreResult};

/// The pairing state file, next to the device identity.
const PAIRING_FILE: &str = "pairing.json";

// ── records ────────────────────────────────────────────────────────────────

/// This device's pairing state.
#[derive(Debug, Clone, uniffi::Record)]
pub struct PairingDevice {
    /// The device id (the fingerprint of its signing key).
    pub device_id: String,
    /// The name other devices see.
    pub name: String,
    /// Whether this device is in a group.
    pub paired: bool,
    /// The group it is in, when it is paired.
    pub group_id: Option<String>,
}

/// A pairing code to show as a QR code (and to copy).
#[derive(Debug, Clone, uniffi::Record)]
pub struct PairingCodeView {
    /// The code itself — base32, dashes and spaces are accepted on the way in.
    pub code: String,
    /// The group the code proposes.
    pub group_id: String,
    /// When the code stops working (epoch seconds).
    pub expires_at: i64,
}

/// A claim waiting on this device's decision.
#[derive(Debug, Clone, uniffi::Record)]
pub struct PairingClaimView {
    pub claim_id: String,
    /// The device that asked to join.
    pub device_id: String,
    /// The name it announced.
    pub name: Option<String>,
    /// The group it asked to join.
    pub group_id: Option<String>,
    pub expires_at: i64,
}

/// One device sharing a group with this one.
#[derive(Debug, Clone, uniffi::Record)]
pub struct PairingPeerView {
    pub device_id: String,
    pub name: Option<String>,
    /// The groups the two of them share.
    pub groups: Vec<String>,
    /// Whether this is the device itself.
    pub is_self: bool,
}

/// The result of approving a claim.
#[derive(Debug, Clone, uniffi::Record)]
pub struct PairingApprovalView {
    /// The group the claim joined.
    pub group_id: String,
    /// The devices that share it now.
    pub members: Vec<PairingPeerView>,
    /// How many wrapped keys the relay took (the relay holds no key itself).
    pub delivered: u32,
}

// ── state ───────────────────────────────────────────────────────────────────

/// The group this device is in and its key — the same shape the desktop
/// engine persists.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairingFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group_id: Option<String>,
    /// Hex of the 32-byte group key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group_key: Option<String>,
}

fn state_path(data_dir: &Path) -> PathBuf {
    data_dir.join(PAIRING_FILE)
}

fn read_state(data_dir: &Path) -> PairingFile {
    std::fs::read_to_string(state_path(data_dir))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// Write the pairing state, owner-readable only: it holds the group's key.
fn write_state(data_dir: &Path, state: &PairingFile) -> Result<(), CoreError> {
    let path = state_path(data_dir);
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|err| CoreError::Internal {
            message: format!("could not serialize the pairing state: {err}"),
        })?;
    std::fs::write(&path, bytes).map_err(|err| CoreError::Storage {
        message: format!("could not write the pairing state: {err}"),
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn hex32(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut bytes = [0u8; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        let pair = &text[index * 2..index * 2 + 2];
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(bytes)
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A fresh group id: 16 random bytes, hex.
fn random_group_id() -> String {
    let mut bytes = [0u8; 16];
    rand_core::OsRng.fill_bytes(&mut bytes);
    hex_encode(&bytes)
}

/// The name other devices see for this one.
fn device_name() -> String {
    std::env::var("ZERON_DEVICE_NAME").unwrap_or_else(|_| "device".to_owned())
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs() as i64)
        .unwrap_or_default()
}

/// This device's identity, created on first use.
fn device(data_dir: &Path) -> Result<zc::pairing::DeviceIdentity, CoreError> {
    zc::pairing::DeviceIdentity::load_or_create(data_dir).map_err(|err| CoreError::Auth {
        message: format!("could not load this device's identity: {err}"),
    })
}

// ── exported ───────────────────────────────────────────────────────────────

/// This device's pairing state: its id, its name, and the group it is in.
#[uniffi::export]
pub fn pairing_device(data_dir: String, _relay_url: String) -> CoreResult<PairingDevice> {
    let dir = PathBuf::from(data_dir);
    let device = device(&dir)?;
    let state = read_state(&dir);
    Ok(PairingDevice {
        device_id: device.device_id().to_owned(),
        name: device_name(),
        paired: state.group_id.is_some(),
        group_id: state.group_id.clone(),
    })
}

/// A pairing code to show as a QR code, and to copy for a typed entry.
#[uniffi::export]
pub fn pairing_new_code(data_dir: String, _relay_url: String) -> CoreResult<PairingCodeView> {
    let dir = PathBuf::from(data_dir);
    let device = device(&dir)?;
    let group = read_state(&dir)
        .group_id
        .unwrap_or_else(random_group_id);
    let code = device
        .new_code(&group, now_secs())
        .map_err(|err| CoreError::Auth {
            message: format!("could not create a pairing code: {err}"),
        })?;
    Ok(PairingCodeView {
        code: code.encode(),
        group_id: code.group_id_hex(),
        expires_at: code.expires_at,
    })
}

/// Present another device's pairing code. The claim waits on that device's
/// approval; the joiner collects the group key once it is approved.
#[uniffi::export]
pub async fn pairing_claim(
    data_dir: String,
    relay_url: String,
    code: String,
) -> CoreResult<String> {
    let dir = PathBuf::from(data_dir);
    let device = device(&dir)?;
    let receipt = on_runtime({
        let device = device.clone();
        async move {
        let parsed = zc::pairing::PairingCode::decode(code.trim()).map_err(|err| {
            zc::ClientError::InvalidArgument(format!("that is not a pairing code: {err}"))
        })?;
        zc::pairing::claim(&relay_url, &parsed, &device, None, None)
            .await
            .map_err(|err| zc::ClientError::Auth(format!("the relay refused the code: {err}")))
        }
    })
    .await?;
    Ok(receipt.claim_id)
}

/// Collect what the relay holds for this device: the group key an approving
/// device wrapped to it, and its membership. A device that was approved is
/// paired once this returns `paired: true`.
#[uniffi::export]
pub async fn pairing_collect(
    data_dir: String,
    relay_url: String,
) -> CoreResult<PairingDevice> {
    let dir = PathBuf::from(data_dir);
    let device = device(&dir)?;
    let (deliveries, peers) = on_runtime({
        let device = device.clone();
        async move {
        let deliveries = zc::pairing::fetch_keys(&relay_url, &device)
            .await
            .map_err(|err| zc::ClientError::Auth(format!("could not collect keys: {err}")))?;
        let peers = zc::pairing::peers(&relay_url, &device)
            .await
            .map_err(|err| zc::ClientError::Auth(format!("could not read peers: {err}")))?;
        Ok((deliveries, peers))
        }
    })
    .await?;

    let mut state = read_state(&dir);
    for delivery in deliveries {
        let Ok(key) = delivery.wrapped_key.unwrap_with(&device) else {
            continue;
        };
        state.group_id = Some(delivery.group_id.clone());
        state.group_key = Some(hex_encode(key.as_bytes()));
    }
    if state.group_id.is_none() {
        // Membership without a key: the device is in the group but has not
        // collected its key yet (the approving device still has to deliver
        // it).
        if let Some(group) = peers.groups.first() {
            state.group_id = Some(group.clone());
        }
    }
    if state.group_id.is_some() {
        write_state(&dir, &state)?;
    }
    Ok(PairingDevice {
        device_id: device.device_id().to_owned(),
        name: device_name(),
        paired: state.group_id.is_some() && state.group_key.is_some(),
        group_id: state.group_id.clone(),
    })
}

/// The claims waiting on this device's decision.
#[uniffi::export]
pub async fn pairing_pending(
    data_dir: String,
    relay_url: String,
) -> CoreResult<Vec<PairingClaimView>> {
    let dir = PathBuf::from(data_dir);
    let device = device(&dir)?;
    let claims = on_runtime({
        let device = device.clone();
        async move {
        zc::pairing::pending(&relay_url, &device)
            .await
            .map_err(|err| zc::ClientError::Auth(format!("could not read claims: {err}")))
        }
    })
    .await?;
    Ok(claims
        .into_iter()
        .map(|claim| PairingClaimView {
            claim_id: claim.claim_id,
            device_id: claim.device_id,
            name: claim.name,
            group_id: claim.group_id,
            expires_at: claim.expires_at,
        })
        .collect())
}

/// Approve a claim: mint a group key and wrap it to every member, including
/// the one that just claimed. The relay stores the wrapped key and hands it
/// over once — it never sees an unwrapped key.
#[uniffi::export]
pub async fn pairing_approve(
    data_dir: String,
    relay_url: String,
    claim_id: String,
) -> CoreResult<PairingApprovalView> {
    let dir = PathBuf::from(data_dir);
    let device = device(&dir)?;
    let state = read_state(&dir);

    let (approval, members) = on_runtime({
        let relay_url = relay_url.clone();
        let claim_id = claim_id.clone();
        let device = device.clone();
        let group = state.group_id.clone();
        async move {
            // A device that is already in a group keeps its own; a device
            // that joins one proposes the group the claim names.
            let requested = match group {
                Some(group) => group,
                None => {
                    let claims = zc::pairing::pending(&relay_url, &device)
                        .await
                        .map_err(|err| {
                            zc::ClientError::Auth(format!("could not read claims: {err}"))
                        })?;
                    claims
                        .into_iter()
                        .find(|claim| claim.claim_id == claim_id)
                        .and_then(|claim| claim.group_id)
                        .unwrap_or_else(random_group_id)
                }
            };
            let approval = zc::pairing::approve(&relay_url, &device, &claim_id, &requested, None)
                .await
                .map_err(|err| {
                    zc::ClientError::Auth(format!("the relay refused the approval: {err}"))
                })?;
            let members = approval.members.clone();
            Ok((approval, members))
        }
    })
    .await?;

    let key = zc::pairing::GroupKey::random();
    let mut deliveries = Vec::new();
    for member in &members {
        let Some(kex) = hex32(&member.kex_pub) else {
            continue;
        };
        let Ok(wrapped) = key.wrap_to(&kex) else {
            continue;
        };
        deliveries.push((member.device_id.clone(), wrapped));
    }
    let delivered = on_runtime({
        let relay_url = relay_url.clone();
        let device = device.clone();
        let group_id = approval.group_id.clone();
        let deliveries = deliveries.clone();
        async move {
            zc::pairing::deliver_keys(&relay_url, &device, &group_id, &deliveries)
                .await
                .map_err(|err| {
                    zc::ClientError::Auth(format!("could not deliver the group key: {err}"))
                })?;
            Ok(deliveries.len())
        }
    })
    .await?;

    // The approving device keeps its own copy of the key.
    let mut next = state;
    next.group_id = Some(approval.group_id.clone());
    next.group_key = Some(hex_encode(key.as_bytes()));
    write_state(&dir, &next)?;

    Ok(PairingApprovalView {
        group_id: approval.group_id.clone(),
        members: members
            .into_iter()
            .map(|member| PairingPeerView {
                is_self: member.device_id == device.device_id(),
                device_id: member.device_id,
                name: member.name,
                groups: vec![approval.group_id.clone()],
            })
            .collect(),
        delivered: delivered as u32,
    })
}

/// Reject a claim without granting membership.
#[uniffi::export]
pub async fn pairing_reject(
    data_dir: String,
    relay_url: String,
    claim_id: String,
) -> CoreResult<()> {
    let dir = PathBuf::from(data_dir);
    let device = device(&dir)?;
    on_runtime(async move {
        zc::pairing::reject(&relay_url, &device, &claim_id)
            .await
            .map_err(|err| zc::ClientError::Auth(format!("could not reject the claim: {err}")))
    })
    .await?;
    Ok(())
}

/// Every device sharing a group with this one.
#[uniffi::export]
pub async fn pairing_peers(
    data_dir: String,
    relay_url: String,
) -> CoreResult<Vec<PairingPeerView>> {
    let dir = PathBuf::from(data_dir);
    let device = device(&dir)?;
    let peers = on_runtime({
        let device = device.clone();
        async move {
        zc::pairing::peers(&relay_url, &device)
            .await
            .map_err(|err| zc::ClientError::Auth(format!("could not read peers: {err}")))
        }
    })
    .await?;
    Ok(peers
        .peers
        .into_iter()
        .map(|peer| PairingPeerView {
            is_self: peer.device_id == device.device_id(),
            device_id: peer.device_id,
            name: peer.name,
            groups: peer.groups,
        })
        .collect())
}

/// Remove a device from every shared group, then re-key the ones that
/// remain: a new group key, wrapped to each survivor.
#[uniffi::export]
pub async fn pairing_revoke(
    data_dir: String,
    relay_url: String,
    device_id: String,
) -> CoreResult<()> {
    let dir = PathBuf::from(data_dir);
    let device = device(&dir)?;
    let state = read_state(&dir);
    let (revocation, members) = on_runtime({
        let relay_url = relay_url.clone();
        let device = device.clone();
        let device_id = device_id.clone();
        async move {
            let revocation = zc::pairing::revoke(&relay_url, &device, &device_id)
                .await
                .map_err(|err| zc::ClientError::Auth(format!("could not revoke: {err}")))?;
            let members = revocation.members.clone();
            Ok((revocation, members))
        }
    })
    .await?;

    // Re-key the group the revoked device was in.
    if let Some(group_id) = state
        .group_id
        .clone()
        .filter(|group| revocation.group_ids.contains(group))
    {
        let key = zc::pairing::GroupKey::random();
        let mut deliveries = Vec::new();
        for member in &members {
            let Some(kex) = hex32(&member.kex_pub) else {
                continue;
            };
            let Ok(wrapped) = key.wrap_to(&kex) else {
                continue;
            };
            deliveries.push((member.device_id.clone(), wrapped));
        }
        let group_for_delivery = group_id.clone();
        on_runtime({
            let relay_url = relay_url.clone();
            let device = device.clone();
            let deliveries = deliveries.clone();
            async move {
                zc::pairing::deliver_keys(&relay_url, &device, &group_for_delivery, &deliveries)
                    .await
                    .map_err(|err| {
                        zc::ClientError::Auth(format!("could not deliver the new key: {err}"))
                    })?;
                Ok(())
            }
        })
        .await?;
        let mut next = state.clone();
        next.group_id = Some(group_id);
        next.group_key = Some(hex_encode(key.as_bytes()));
        write_state(&dir, &next)?;
    }
    Ok(())
}

/// Leave the group: this device keeps its identity and its local data, and
/// is local-only again.
#[uniffi::export]
pub fn pairing_unpair(data_dir: String) -> CoreResult<()> {
    let dir = PathBuf::from(data_dir);
    write_state(&dir, &PairingFile::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_keeps_its_identity_across_calls() {
        let dir = tempfile::tempdir().unwrap();
        let first = pairing_device(dir.path().to_string_lossy().to_string(), String::new())
            .expect("the device");
        assert!(!first.paired, "a fresh device is in no group");
        assert_eq!(first.group_id, None);

        let second = pairing_device(dir.path().to_string_lossy().to_string(), String::new())
            .expect("the device again");
        assert_eq!(
            second.device_id, first.device_id,
            "the identity is the device's, not a fresh one per call"
        );
    }

    #[test]
    fn the_pairing_state_holds_the_group_and_its_key() {
        let dir = tempfile::tempdir().unwrap();
        let state = PairingFile {
            group_id: Some("ab".repeat(16)),
            group_key: Some(hex_encode(&[7u8; 32])),
        };
        write_state(dir.path(), &state).expect("write the state");
        assert_eq!(read_state(dir.path()).group_id, state.group_id);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(state_path(dir.path()))
                .expect("the state file")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "the group key is owner-only");
        }

        // Leaving the group forgets it, and keeps the identity.
        pairing_unpair(dir.path().to_string_lossy().to_string()).expect("unpair");
        assert_eq!(read_state(dir.path()).group_id, None);
        let device = pairing_device(dir.path().to_string_lossy().to_string(), String::new())
            .expect("the device");
        assert!(!device.paired);
    }

    #[test]
    fn a_code_names_a_group_and_expires() {
        let dir = tempfile::tempdir().unwrap();
        let code = pairing_new_code(dir.path().to_string_lossy().to_string(), String::new())
            .expect("a pairing code");
        assert_eq!(code.group_id.len(), 32, "the group id is hex");
        assert!(code.expires_at > now_secs(), "the code has a future expiry");
        assert!(!code.code.is_empty());
        // The code is what the other device types in.
        let parsed = zc::pairing::PairingCode::decode(&code.code).expect("the code parses");
        assert_eq!(parsed.group_id_hex(), code.group_id);
    }
}
