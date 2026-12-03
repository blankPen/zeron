//! Workspace profile identity and storage boundaries.
//!
//! Stores, journals, and uploads are profile-scoped. Repositories, worktrees,
//! agent credentials, UI settings, and the device id remain device-scoped under
//! the engine data directory.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeron_proto::WorkspaceScope;

use crate::EngineError;

const LOCAL_PROFILE_FILE: &str = "local-profile.json";
const LOCAL_ORG_ID: &str = "local";
const LEGACY_UPLOADS_DIR: &str = "uploads";
const LEGACY_UPLOADS_OWNER_FILE: &str = "legacy-uploads-owner.json";
/// Marks the one-time `orgs/` → `groups/` move (`docs/plans/2026-12-02-device-pairing.md`).
const LEGACY_ORGS_MARKER: &str = "orgs-to-groups.json";

/// A resolved, immutable identity and storage boundary for one engine runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineProfile {
    scope: WorkspaceScope,
    device_root: PathBuf,
    store_root: PathBuf,
    uploads_root: PathBuf,
    org_id: String,
    user_id: String,
}

impl EngineProfile {
    /// Load or create the installation's stable local identity.
    pub fn local(data_dir: &Path) -> Result<Self, EngineError> {
        let profile_id = load_or_create_local_profile_id(data_dir)?;
        let store_root = data_dir.join("profiles").join("local");
        Ok(Self {
            scope: WorkspaceScope::Local,
            device_root: data_dir.to_path_buf(),
            uploads_root: store_root.join("uploads"),
            store_root,
            org_id: LOCAL_ORG_ID.to_string(),
            user_id: profile_id,
        })
    }

    /// Resolve an authenticated profile under its account-specific storage root.
    pub fn synced(data_dir: &Path, org_id: &str, user_id: &str) -> Self {
        Self::account_scoped(data_dir, org_id, user_id, WorkspaceScope::Synced)
    }

    /// A paired device's profile: `groups/<group>/<device>/`.
    ///
    /// `docs/plans/2026-12-02-device-pairing.md` replaces the account tree
    /// (`orgs/<org>/<user>/`) with one directory per group; the device id keeps
    /// its own profile, so two members of a group never share local state.
    pub fn paired(data_dir: &Path, group_id: &str, device_id: &str) -> Self {
        let store_root = data_dir
            .join("groups")
            .join(sanitize_path_id(group_id))
            .join(sanitize_path_id(device_id));
        Self {
            scope: WorkspaceScope::Synced,
            device_root: data_dir.to_path_buf(),
            uploads_root: store_root.join("uploads"),
            store_root,
            org_id: group_id.to_string(),
            user_id: device_id.to_string(),
        }
    }

    /// Resolve the explicit development profile under its account-specific storage root.
    pub fn development(data_dir: &Path, org_id: &str, user_id: &str) -> Self {
        Self::account_scoped(data_dir, org_id, user_id, WorkspaceScope::Development)
    }

    fn account_scoped(data_dir: &Path, org_id: &str, user_id: &str, scope: WorkspaceScope) -> Self {
        let store_root = data_dir
            .join("orgs")
            .join(sanitize_path_id(org_id))
            .join(sanitize_path_id(user_id));
        Self {
            scope,
            device_root: data_dir.to_path_buf(),
            uploads_root: store_root.join("uploads"),
            store_root,
            org_id: org_id.to_string(),
            user_id: user_id.to_string(),
        }
    }

    pub fn scope(&self) -> WorkspaceScope {
        self.scope
    }

    pub fn device_root(&self) -> &Path {
        &self.device_root
    }

    pub fn store_root(&self) -> &Path {
        &self.store_root
    }

    pub fn uploads_root(&self) -> &Path {
        &self.uploads_root
    }

    pub fn org_id(&self) -> &str {
        &self.org_id
    }

    pub fn user_id(&self) -> &str {
        &self.user_id
    }

    /// Claim the historical device-global uploads cache for one account.
    ///
    /// Legacy transcript entries persist absolute paths under `{data_dir}/uploads`,
    /// so moving the directory would break them. The first account opened after
    /// upgrade becomes its durable owner and may read it as a compatibility
    /// fallback. New writes always use [`Self::uploads_root`], and other accounts
    /// never receive the fallback root.
    pub(crate) fn claim_legacy_uploads_root(&self) -> Result<Option<PathBuf>, EngineError> {
        if self.scope == WorkspaceScope::Local {
            return Ok(None);
        }

        let legacy_root = self.device_root.join(LEGACY_UPLOADS_DIR);
        let metadata = match std::fs::metadata(&legacy_root) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        if !metadata.is_dir() {
            return Err(EngineError::Other(format!(
                "invalid legacy uploads cache {}: expected a directory",
                legacy_root.display()
            )));
        }

        let owner_path = self.device_root.join(LEGACY_UPLOADS_OWNER_FILE);
        let expected = LegacyUploadsOwner {
            org_id: self.org_id.clone(),
            user_id: self.user_id.clone(),
        };
        let owner = match read_legacy_uploads_owner(&owner_path) {
            Ok(owner) => owner,
            Err(ProfileReadError::Missing) => {
                publish_legacy_uploads_owner(&owner_path, &expected)?;
                read_legacy_uploads_owner(&owner_path).map_err(ProfileReadError::into_engine)?
            }
            Err(ProfileReadError::Engine(err)) => return Err(err),
        };

        Ok((owner == expected).then_some(legacy_root))
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocalProfileFile {
    id: Uuid,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyUploadsOwner {
    org_id: String,
    user_id: String,
}

fn load_or_create_local_profile_id(data_dir: &Path) -> Result<String, EngineError> {
    std::fs::create_dir_all(data_dir)?;
    let path = data_dir.join(LOCAL_PROFILE_FILE);
    match read_local_profile_id(&path) {
        Ok(id) => return Ok(id),
        Err(ProfileReadError::Missing) => {}
        Err(ProfileReadError::Engine(err)) => return Err(err),
    }

    let id = Uuid::new_v4();
    let mut bytes = serde_json::to_vec_pretty(&LocalProfileFile { id })
        .map_err(|err| EngineError::Other(format!("serialize local profile: {err}")))?;
    bytes.push(b'\n');

    // Publish a fully-written same-directory file without replacing a profile
    // another process may have created concurrently.
    let temp_path = data_dir.join(format!(
        ".{LOCAL_PROFILE_FILE}.tmp-{}-{}",
        std::process::id(),
        Uuid::new_v4()
    ));
    let write_result = (|| -> Result<(), EngineError> {
        let mut temp = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)?;
        temp.write_all(&bytes)?;
        temp.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&temp_path);
        return Err(err);
    }

    let publish_result = std::fs::hard_link(&temp_path, &path);
    let _ = std::fs::remove_file(&temp_path);
    match publish_result {
        Ok(()) => Ok(id.to_string()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            read_local_profile_id(&path).map_err(ProfileReadError::into_engine)
        }
        Err(err) => Err(err.into()),
    }
}

enum ProfileReadError {
    Missing,
    Engine(EngineError),
}

impl ProfileReadError {
    fn into_engine(self) -> EngineError {
        match self {
            Self::Missing => EngineError::Other("local profile disappeared during creation".into()),
            Self::Engine(err) => err,
        }
    }
}

fn read_local_profile_id(path: &Path) -> Result<String, ProfileReadError> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(ProfileReadError::Missing);
        }
        Err(err) => return Err(ProfileReadError::Engine(err.into())),
    };
    let profile: LocalProfileFile = serde_json::from_slice(&bytes).map_err(|err| {
        ProfileReadError::Engine(EngineError::Other(format!(
            "invalid local profile {}: {err}",
            path.display()
        )))
    })?;
    if profile.id.is_nil() {
        return Err(ProfileReadError::Engine(EngineError::Other(format!(
            "invalid local profile {}: id must not be nil",
            path.display()
        ))));
    }
    Ok(profile.id.to_string())
}

fn read_legacy_uploads_owner(path: &Path) -> Result<LegacyUploadsOwner, ProfileReadError> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(ProfileReadError::Missing);
        }
        Err(err) => return Err(ProfileReadError::Engine(err.into())),
    };
    serde_json::from_slice(&bytes).map_err(|err| {
        ProfileReadError::Engine(EngineError::Other(format!(
            "invalid legacy uploads owner {}: {err}",
            path.display()
        )))
    })
}

fn publish_legacy_uploads_owner(
    path: &Path,
    owner: &LegacyUploadsOwner,
) -> Result<(), EngineError> {
    let mut bytes = serde_json::to_vec_pretty(owner)
        .map_err(|err| EngineError::Other(format!("serialize legacy uploads owner: {err}")))?;
    bytes.push(b'\n');
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(LEGACY_UPLOADS_OWNER_FILE);
    let temp_path = path.with_file_name(format!(
        ".{file_name}.tmp-{}-{}",
        std::process::id(),
        Uuid::new_v4()
    ));
    let write_result = (|| -> Result<(), EngineError> {
        let mut temp = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)?;
        temp.write_all(&bytes)?;
        temp.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&temp_path);
        return Err(err);
    }

    let publish_result = std::fs::hard_link(&temp_path, path);
    let _ = std::fs::remove_file(&temp_path);
    match publish_result {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err.into()),
    }
}

/// Filesystem-safe form of an org/user id used by the historical synced layout.
fn sanitize_path_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The group a legacy organization's tree moves to: a stable function of the
/// old org id, so every device that migrated the same org lands in one group
/// (and a first pairing code can propose it). `hex(sha256("zeron/legacy-org/v1:" + org))[..32]`.
pub fn legacy_group_id(org_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"zeron/legacy-org/v1:");
    hasher.update(org_id.as_bytes());
    let digest = hasher.finalize();
    digest[..16].iter().map(|byte| format!("{byte:02x}")).collect()
}

/// What the migration marker records: the orgs it moved and the group a first
/// pairing code should adopt.
#[derive(Debug, Default, Serialize, Deserialize)]
struct LegacyOrgsMarker {
    version: u32,
    #[serde(default)]
    groups: Vec<LegacyOrg>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    adopted: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct LegacyOrg {
    org: String,
    group: String,
    #[serde(default)]
    bytes: u64,
}

/// Move account-scoped trees to pairing profiles, once
/// (`docs/plans/2026-12-02-device-pairing.md`, Migration).
///
/// `orgs/<org>/<user>/` → `groups/<legacy group>/<device>/`, one group per old
/// organization. The old tree is left as it is (kept for one release, read
/// only now); a marker in the data directory keeps a second launch from
/// copying anything twice. Returns the group whose tree held the most data: a
/// first pairing code proposes it, so the chats an installation already has
/// come along into the group it pairs.
pub fn migrate_legacy_orgs(
    data_dir: &Path,
    device_id: &str,
) -> std::io::Result<Option<String>> {
    let marker_path = data_dir.join(LEGACY_ORGS_MARKER);
    if let Ok(raw) = std::fs::read_to_string(&marker_path) {
        return Ok(serde_json::from_str::<LegacyOrgsMarker>(&raw)
            .ok()
            .and_then(|marker| marker.adopted));
    }
    let orgs = data_dir.join("orgs");
    if !orgs.is_dir() {
        // Nothing to move; no marker either (one is written the day there is).
        return Ok(None);
    }
    let mut marker = LegacyOrgsMarker {
        version: 1,
        ..LegacyOrgsMarker::default()
    };
    if let Ok(entries) = std::fs::read_dir(&orgs) {
        for org in entries.flatten() {
            if !org.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let org_id = org.file_name().to_string_lossy().into_owned();
            let group = legacy_group_id(&org_id);
            let dest = data_dir
                .join("groups")
                .join(sanitize_path_id(&group))
                .join(sanitize_path_id(device_id));
            let mut bytes = 0;
            let mut moved = false;
            if let Ok(users) = std::fs::read_dir(org.path()) {
                for user in users.flatten() {
                    if !user.file_type().is_ok_and(|kind| kind.is_dir()) {
                        continue;
                    }
                    bytes += copy_tree(&user.path(), &dest)?;
                    moved = true;
                }
            }
            if !moved {
                continue;
            }
            let better = match &marker.adopted {
                None => true,
                Some(group) => marker
                    .groups
                    .iter()
                    .find(|entry| &entry.group == group)
                    .is_none_or(|entry| bytes > entry.bytes),
            };
            if better {
                marker.adopted = Some(group.clone());
            }
            marker.groups.push(LegacyOrg {
                org: org_id,
                group,
                bytes,
            });
        }
    }
    if marker.groups.is_empty() {
        return Ok(None);
    }
    let bytes = serde_json::to_vec_pretty(&marker).unwrap_or_default();
    let _ = std::fs::write(&marker_path, &bytes);
    tracing::info!(
        orgs = marker.groups.len(),
        adopted = marker.adopted.as_deref().unwrap_or(""),
        "moved legacy organizations to group profiles"
    );
    Ok(marker.adopted)
}

/// Copy this installation's local workspace into the group it just joined.
///
/// A device that worked locally before pairing has its chats in
/// `profiles/local`; the group's store starts empty, so a paired workspace
/// would look as if the chats were lost. The local tree is COPIED, never
/// moved: it stays where it is, so a mistake is reversible.
///
/// A group store that already holds anything wins: two CRDT stores are not
/// merged by a copy, and the group's own history is the one that counts.
pub fn adopt_local_store(
    data_dir: &Path,
    group_id: &str,
    device_id: &str,
) -> std::io::Result<Option<u64>> {
    let local_root = data_dir.join("profiles").join("local");
    let group_root = data_dir
        .join("groups")
        .join(sanitize_path_id(group_id))
        .join(sanitize_path_id(device_id));
    if !store_holds_content(&local_root) || store_holds_content(&group_root) {
        return Ok(None);
    }
    let bytes = copy_tree(&local_root, &group_root)?;
    Ok(Some(bytes))
}

/// Whether a store root holds anything worth adopting: a chats database with
/// content, or uploads.
fn store_holds_content(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        if entry.file_name() == "chats.sqlite3" {
            return std::fs::metadata(&path)
                .map(|meta| meta.len() > 0)
                .unwrap_or(false);
        }
        if path.is_dir() {
            // An uploads directory counts only when it holds something.
            return std::fs::read_dir(&path)
                .map(|mut entries| entries.next().is_some())
                .unwrap_or(false);
        }
        false
    })
}

/// Every file under `from` copied to `to` (existing files kept: pairing data
/// written since is newer), returning the bytes copied.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<u64> {
    let mut copied = 0;
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)?.flatten() {
        let path = entry.path();
        let dest = to.join(entry.file_name());
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            Err(_) => continue,
        };
        if kind.is_dir() {
            copied += copy_tree(&path, &dest)?;
        } else if kind.is_file() && !dest.exists() {
            std::fs::copy(&path, &dest)?;
            copied += std::fs::metadata(&dest).map(|meta| meta.len()).unwrap_or(0);
        }
    }
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paired_device_adopts_its_local_workspace_into_the_group() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("profiles/local");
        std::fs::create_dir_all(local.join("uploads")).unwrap();
        std::fs::write(local.join("chats.sqlite3"), b"rows").unwrap();
        std::fs::write(local.join("uploads/a.png"), b"png").unwrap();
        let group = "ab".repeat(16);
        let device = "cd".repeat(16);

        let adopted = adopt_local_store(dir.path(), &group, &device).unwrap();
        assert!(adopted.expect("the local tree was adopted") > 0);

        let group_root = dir.path().join("groups").join(&group).join(&device);
        assert!(
            group_root.join("chats.sqlite3").is_file(),
            "the group's store holds the chats this device had"
        );
        assert!(group_root.join("uploads/a.png").is_file());
        assert!(
            local.join("chats.sqlite3").is_file(),
            "the local tree stays: a copy, not a move"
        );

        // A second adoption adopts nothing: the group store has content.
        assert_eq!(adopt_local_store(dir.path(), &group, &device).unwrap(), None);
    }

    #[test]
    fn a_group_store_that_holds_its_own_history_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("profiles/local");
        std::fs::create_dir_all(&local).unwrap();
        std::fs::write(local.join("chats.sqlite3"), b"local rows").unwrap();
        let group = "ab".repeat(16);
        let device = "cd".repeat(16);
        let group_root = dir.path().join("groups").join(&group).join(&device);
        std::fs::create_dir_all(&group_root).unwrap();
        std::fs::write(group_root.join("chats.sqlite3"), b"group rows").unwrap();

        assert_eq!(adopt_local_store(dir.path(), &group, &device).unwrap(), None);
        assert_eq!(
            std::fs::read(group_root.join("chats.sqlite3")).unwrap(),
            b"group rows",
            "the group's own history wins"
        );
    }

    #[test]
    fn paired_profiles_live_under_their_group_and_device() {
        let dir = tempfile::tempdir().unwrap();
        let profile = EngineProfile::paired(dir.path(), &"ab".repeat(16), &"cd".repeat(16));
        assert_eq!(profile.scope(), WorkspaceScope::Synced);
        assert_eq!(profile.org_id(), "ab".repeat(16));
        assert_eq!(profile.user_id(), "cd".repeat(16));
        assert_eq!(
            profile.store_root(),
            dir.path().join("groups").join("ab".repeat(16)).join("cd".repeat(16))
        );
        // Two devices of one group own separate local state.
        let other = EngineProfile::paired(dir.path(), &"ab".repeat(16), &"ef".repeat(16));
        assert_ne!(profile.store_root(), other.store_root());
        assert!(!dir.path().join("orgs").exists());
    }

    #[test]
    fn a_legacy_org_moves_to_its_group_tree_once() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("orgs/acme/user-1");
        std::fs::create_dir_all(legacy.join("store")).unwrap();
        std::fs::write(legacy.join("store/chats.sqlite3"), b"rows").unwrap();
        let device = "cd".repeat(16);
        let group = legacy_group_id("acme");

        let adopted = migrate_legacy_orgs(dir.path(), &device).unwrap();
        assert_eq!(adopted.as_deref(), Some(group.as_str()));
        let moved = dir
            .path()
            .join("groups")
            .join(&group)
            .join(&device)
            .join("store/chats.sqlite3");
        assert_eq!(std::fs::read(&moved).unwrap(), b"rows");
        assert!(
            legacy.join("store/chats.sqlite3").is_file(),
            "the old tree is kept for a release"
        );
        assert!(dir.path().join("orgs-to-groups.json").is_file());

        // A second launch copies nothing again — even with a new file in place.
        std::fs::write(legacy.join("store/other.sqlite3"), b"new").unwrap();
        assert_eq!(migrate_legacy_orgs(dir.path(), &device).unwrap().as_deref(), Some(group.as_str()));
        assert!(!moved.parent().unwrap().join("other.sqlite3").exists());
    }

    #[test]
    fn the_group_a_legacy_org_moves_to_is_a_stable_hash() {
        let group = legacy_group_id("acme");
        assert_eq!(group.len(), 32);
        assert!(group.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(group, legacy_group_id("acme"), "same org, same group");
        assert_ne!(group, legacy_group_id("other"));
        // Pinned: devices must derive the same group across versions.
        assert_eq!(group, legacy_group_id_pinned());
    }

    fn legacy_group_id_pinned() -> String {
        // The digest of "zeron/legacy-org/v1:acme", first 16 bytes, hex.
        "938b8db4869a50efe9d9cd397c9d3f71".to_owned()
    }

    #[test]
    fn local_profile_id_is_stable_and_not_the_dev_identity() {
        let dir = tempfile::tempdir().unwrap();
        let first = EngineProfile::local(dir.path()).unwrap();
        let second = EngineProfile::local(dir.path()).unwrap();

        assert!(!first.user_id().is_empty());
        assert_ne!(first.user_id(), "dev-user");
        assert_eq!(first.user_id(), second.user_id());
        assert!(Uuid::parse_str(first.user_id()).is_ok());
    }

    #[test]
    fn local_profiles_in_different_data_dirs_have_different_ids() {
        let first_dir = tempfile::tempdir().unwrap();
        let second_dir = tempfile::tempdir().unwrap();

        let first = EngineProfile::local(first_dir.path()).unwrap();
        let second = EngineProfile::local(second_dir.path()).unwrap();

        assert_ne!(first.user_id(), second.user_id());
    }

    #[test]
    fn local_profile_resolves_isolated_store_and_upload_roots() {
        let dir = tempfile::tempdir().unwrap();
        let profile = EngineProfile::local(dir.path()).unwrap();
        let local_root = dir.path().join("profiles/local");

        assert_eq!(profile.scope(), WorkspaceScope::Local);
        assert_eq!(profile.store_root(), local_root);
        assert_eq!(profile.uploads_root(), local_root.join("uploads"));
    }

    #[test]
    fn synced_profile_uses_account_scoped_roots() {
        let dir = tempfile::tempdir().unwrap();
        let profile = EngineProfile::synced(dir.path(), "org/example", "user@example.com");

        assert_eq!(profile.scope(), WorkspaceScope::Synced);
        assert_eq!(
            profile.store_root(),
            dir.path().join("orgs/org_example/user_example_com")
        );
        assert_eq!(
            profile.uploads_root(),
            dir.path().join("orgs/org_example/user_example_com/uploads")
        );
    }

    #[test]
    fn legacy_uploads_are_claimed_by_only_one_account() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("uploads")).unwrap();
        let first = EngineProfile::synced(dir.path(), "org-a", "user-a");
        let second = EngineProfile::synced(dir.path(), "org-b", "user-b");

        assert_eq!(
            first.claim_legacy_uploads_root().unwrap(),
            Some(dir.path().join("uploads"))
        );
        assert_eq!(second.claim_legacy_uploads_root().unwrap(), None);
        assert_eq!(
            first.claim_legacy_uploads_root().unwrap(),
            Some(dir.path().join("uploads"))
        );
    }

    #[tokio::test]
    async fn profile_assembler_uses_the_resolved_local_roots() {
        let dir = tempfile::tempdir().unwrap();
        let profile = EngineProfile::local(dir.path()).unwrap();
        let core = crate::EngineCore::assemble_with_profile(
            profile,
            std::sync::Arc::new(crate::default_registry()),
            zeron_proto::HarnessId::Mock,
            None,
        )
        .unwrap();

        assert_eq!(core.workspace_scope(), WorkspaceScope::Local);
        assert_eq!(
            core.uploads.dir(),
            dir.path().join("profiles/local/uploads")
        );
        assert!(dir.path().join("profiles/local").is_dir());
        assert!(!dir.path().join("orgs/dev-org/dev-user").exists());
        core.shutdown().await;
    }

    #[tokio::test]
    async fn development_constructor_uses_account_scoped_uploads() {
        let dir = tempfile::tempdir().unwrap();
        let org_id = crate::env_or("ZERON_ORG_ID", crate::DEFAULT_ORG_ID);
        let user_id = crate::env_or("ZERON_USER_ID", crate::DEFAULT_USER_ID);
        let expected = EngineProfile::development(dir.path(), &org_id, &user_id);
        let core = crate::EngineCore::assemble(
            dir.path(),
            std::sync::Arc::new(crate::default_registry()),
            zeron_proto::HarnessId::Mock,
            None,
        )
        .unwrap();

        assert_eq!(core.workspace_scope(), WorkspaceScope::Development);
        assert_eq!(core.uploads.dir(), expected.store_root().join("uploads"));
        assert!(expected.store_root().is_dir());
        if std::env::var("ZERON_ORG_ID").is_err() && std::env::var("ZERON_USER_ID").is_err() {
            assert_eq!(
                expected.store_root(),
                dir.path().join("orgs/dev-org/dev-user")
            );
        }
        core.shutdown().await;
    }
}
