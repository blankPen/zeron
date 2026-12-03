//! Auth: this device's identity, kept by the engine.
//!
//! **Pairing** (`docs/plans/2026-12-02-device-pairing.md`) is the identity:
//! the device's own Ed25519/X25519 key pair, a **group** it pairs into, and a
//! self-signed short-lived relay JWT minted per request — no account, no
//! refresh token, no session file. [`crate::pairing::Pairing`] owns the group
//! and its key; this module owns the state the rest of the engine watches.
//!
//! Without pairing (a test, or `ZERON_PAIRING=0` while the last account code
//! is cut) the engine runs a **dev** identity: always signed in as the
//! configured user id, which is also the bearer. It has no organization.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::EngineError;
use zeron_rpc::TokenError;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------
// Wire types (feature-inventory §2 AuthRpc)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthUser {
    pub id: String,
    pub email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// AuthStatus stream payload (`SignedOut | SignedIn{user, orgId?}`), where
/// `orgId` is the pairing group (or the dev workspace's id). Serializes as the
/// canonical [`zeron_proto::AuthState`] wire shape (`{"state": "signedIn", …}`)
/// so every client parses one form.
#[derive(Debug, Clone, PartialEq)]
pub enum AuthState {
    SignedOut,
    SignedIn {
        user: AuthUser,
        org_id: Option<String>,
    },
}

impl AuthState {
    pub fn is_signed_in(&self) -> bool {
        matches!(self, AuthState::SignedIn { .. })
    }

    pub fn org_id(&self) -> Option<&str> {
        match self {
            AuthState::SignedIn { org_id, .. } => org_id.as_deref(),
            _ => None,
        }
    }

    pub fn user(&self) -> Option<&AuthUser> {
        match self {
            AuthState::SignedIn { user, .. } => Some(user),
            AuthState::SignedOut => None,
        }
    }

    /// The proto wire twin — the one shape the engine emits over AuthStatus.
    pub fn to_proto(&self) -> zeron_proto::AuthState {
        let profile = |user: &AuthUser| zeron_proto::UserProfile {
            id: user.id.clone(),
            email: user.email.clone(),
            name: user.name.clone(),
        };
        match self {
            AuthState::SignedOut => zeron_proto::AuthState::SignedOut,
            AuthState::SignedIn { user, org_id } => zeron_proto::AuthState::SignedIn {
                user: profile(user),
                org_id: org_id.clone(),
            },
        }
    }
}

impl Serialize for AuthState {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_proto().serialize(serializer)
    }
}

// ---------------------------------------------------------------------------
// Config + construction
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct AuthConfig {
    /// Relay base URL (the room and pairing endpoints).
    pub edge_url: String,
    /// Data dir: the device identity (`device.json`) and pairing state
    /// (`pairing.json`) live here.
    pub data_dir: PathBuf,
    /// Dev-mode bearer/user id (mirrors the old `ZERON_EDGE_TOKEN` behavior).
    pub dev_user_id: String,
    /// Pairing mode (`docs/plans/2026-12-02-device-pairing.md`): identity is
    /// this device's own key, the bearer is a self-signed relay JWT, and the
    /// group replaces the organization.
    pub pairing: bool,
}

impl AuthConfig {
    pub fn new(edge_url: impl Into<String>, data_dir: impl Into<PathBuf>) -> Self {
        Self {
            edge_url: edge_url.into(),
            data_dir: data_dir.into(),
            dev_user_id: "dev-user".into(),
            pairing: false,
        }
    }
}

struct AuthInner {
    config: AuthConfig,
    /// This device's pairing identity; `Some` only in pairing mode that could
    /// load (or create) its key. The bearer is a relay JWT it signs itself.
    pairing: Option<Arc<crate::pairing::Pairing>>,
    state_tx: watch::Sender<AuthState>,
    /// Bumped on every identity change; long-lived dials follow it.
    token_tx: watch::Sender<u64>,
}

/// The auth service — cheap to clone by `Arc`.
#[derive(Clone)]
pub struct Auth {
    inner: Arc<AuthInner>,
}

impl Auth {
    /// Build from config: pairing when `config.pairing`; otherwise the dev
    /// identity.
    pub fn new(config: AuthConfig) -> Self {
        let pairing = if config.pairing {
            // The identity is created once per data dir. The lock keeps two
            // processes (an engine and the CLI) from minting two identities —
            // and two device ids — for one installation.
            let _identity_lock = crate::identity_lock(&config.data_dir);
            match crate::pairing::Pairing::load(&config.data_dir, &config.edge_url) {
                Ok(pairing) => Some(Arc::new(pairing)),
                Err(err) => {
                    // Never fall back to dev mode here: an installation that
                    // asked for pairing and lost its key must not start
                    // signing in as a synthetic dev user. The RPC surface
                    // reports the error.
                    tracing::error!(error = %err, "pairing identity unavailable");
                    None
                }
            }
        } else {
            None
        };
        let initial = match (&pairing, config.pairing) {
            (Some(pairing), _) => pairing_state(pairing),
            (None, true) => AuthState::SignedOut,
            (None, false) => AuthState::SignedIn {
                user: AuthUser {
                    id: config.dev_user_id.clone(),
                    email: config.dev_user_id.clone(),
                    name: None,
                },
                org_id: None,
            },
        };
        let (state_tx, _) = watch::channel(initial);
        let (token_tx, _) = watch::channel(0);
        Self {
            inner: Arc::new(AuthInner {
                config,
                pairing,
                state_tx,
                token_tx,
            }),
        }
    }

    /// The relay this device talks to.
    pub fn edge_url(&self) -> &str {
        &self.inner.config.edge_url
    }

    /// Whether this engine was asked for pairing identity — even if the key
    /// failed to load (then the RPC surface reports it and nothing signs in).
    pub fn pairing_enabled(&self) -> bool {
        self.inner.config.pairing
    }

    /// This device's pairing service, once its key has loaded.
    pub fn pairing(&self) -> Option<&crate::pairing::Pairing> {
        self.inner.pairing.as_deref()
    }

    /// The same service, shared: the sync layer reads the group key from it
    /// on every payload, so it needs a handle that outlives this call.
    pub fn pairing_shared(&self) -> Option<Arc<crate::pairing::Pairing>> {
        self.inner.pairing.clone()
    }

    fn pairing_service(&self) -> Result<&crate::pairing::Pairing, EngineError> {
        self.pairing().ok_or_else(|| {
            EngineError::Other(
                if self.pairing_enabled() {
                    "this device's pairing identity could not be loaded"
                } else {
                    "this engine runs without device pairing"
                }
                .into(),
            )
        })
    }

    /// Re-read the group after a pairing change, so AuthStatus and room dials
    /// follow it (a fresh bearer is minted per dial anyway).
    fn announce_pairing(&self) {
        if let Some(pairing) = &self.inner.pairing {
            self.inner.state_tx.send_replace(pairing_state(pairing));
            self.inner
                .token_tx
                .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
        }
    }

    /// Local pairing state, collecting any wrapped key / membership the relay
    /// holds for this device (how a joiner learns it was approved).
    pub async fn pairing_status(&self) -> Result<crate::pairing::PairingStatus, EngineError> {
        let pairing = self.pairing_service()?;
        let status = pairing.sync().await.map_err(crate::pairing::engine_error)?;
        self.announce_pairing();
        Ok(status)
    }

    /// Mint a pairing code to show on this device.
    pub fn pairing_new_code(&self) -> Result<crate::pairing::PairingCodeView, EngineError> {
        self.pairing_service()?
            .new_code()
            .map_err(crate::pairing::engine_error)
    }

    /// Name this device, as the other devices see it.
    pub async fn pairing_set_name(&self, name: &str) -> Result<String, EngineError> {
        let pairing = self.pairing_service()?;
        pairing
            .set_name(name)
            .await
            .map_err(crate::pairing::engine_error)
    }

    /// Present another device's code (the joiner's half of pairing).
    pub async fn pairing_claim(
        &self,
        code: &str,
    ) -> Result<crate::pairing::ClaimView, EngineError> {
        let pairing = self.pairing_service()?;
        pairing
            .claim(code)
            .await
            .map_err(crate::pairing::engine_error)
    }

    /// Claims waiting on this device's decision.
    pub async fn pairing_pending(
        &self,
    ) -> Result<Vec<crate::pairing::PendingView>, EngineError> {
        self.pairing_service()?
            .pending()
            .await
            .map_err(crate::pairing::engine_error)
    }

    /// Approve a claim: membership is recorded, then this device mints a new
    /// group key and wraps it to every member.
    pub async fn pairing_approve(
        &self,
        claim_id: &str,
    ) -> Result<crate::pairing::ApprovalView, EngineError> {
        let pairing = self.pairing_service()?;
        let approval = pairing
            .approve(claim_id)
            .await
            .map_err(crate::pairing::engine_error)?;
        self.announce_pairing();
        Ok(approval)
    }

    pub async fn pairing_reject(&self, claim_id: &str) -> Result<(), EngineError> {
        self.pairing_service()?
            .reject(claim_id)
            .await
            .map_err(crate::pairing::engine_error)
    }

    /// Every device sharing this device's group.
    pub async fn pairing_peers(&self) -> Result<Vec<crate::pairing::PeerView>, EngineError> {
        self.pairing_service()?
            .peers()
            .await
            .map_err(crate::pairing::engine_error)
    }

    /// Revoke a device and re-key everyone who remains.
    pub async fn pairing_revoke(
        &self,
        target: &str,
    ) -> Result<crate::pairing::RevocationView, EngineError> {
        let pairing = self.pairing_service()?;
        let revocation = pairing
            .revoke(target)
            .await
            .map_err(crate::pairing::engine_error)?;
        self.announce_pairing();
        Ok(revocation)
    }

    /// Leave the group on this device (the identity and local data stay).
    pub fn pairing_unpair(&self) -> Result<(), EngineError> {
        let pairing = self.pairing_service()?;
        pairing.unpair().map_err(crate::pairing::engine_error)?;
        self.announce_pairing();
        Ok(())
    }

    /// Whether this device keeps its chats local while signed in
    /// ([`zeron_proto::KEEP_CHATS_LOCAL_FILE`] in the data dir). Only
    /// [`crate::Engine::initial_workspace_scope`] should act on it, once.
    pub fn keeps_chats_local(&self) -> bool {
        zeron_proto::keeps_chats_local(&self.inner.config.data_dir)
    }

    /// Live auth status (current value + changes).
    pub fn watch_state(&self) -> watch::Receiver<AuthState> {
        self.inner.state_tx.subscribe()
    }

    pub fn state(&self) -> AuthState {
        self.inner.state_tx.borrow().clone()
    }

    /// The signed-in identity that scopes local storage and rooms: this
    /// device's own fingerprint in pairing mode; the dev user otherwise.
    /// `None` = nothing signed in (a pairing installation whose key failed).
    pub fn user_id(&self) -> Option<String> {
        if let Some(pairing) = &self.inner.pairing {
            return Some(pairing.device_id().to_owned());
        }
        if self.inner.config.pairing {
            return None;
        }
        let dev = &self.inner.config.dev_user_id;
        Some(dev.split('@').next().unwrap_or(dev).to_string())
    }

    /// Current bearer: a self-signed relay JWT in pairing mode (freshly
    /// minted, it never needs refreshing) or the dev id.
    pub async fn access_token(&self) -> Result<String, TokenError> {
        if let Some(pairing) = &self.inner.pairing {
            return Ok(pairing.relay_jwt());
        }
        if self.inner.config.pairing {
            return Err(TokenError::SignedOut);
        }
        Ok(self.inner.config.dev_user_id.clone())
    }

    pub fn sign_out(&self) {
        // Pairing has no session to sign out of: leaving the group is the
        // operation. The identity stays, so re-pairing keeps local data.
        if let Some(pairing) = &self.inner.pairing {
            if let Err(err) = pairing.unpair() {
                tracing::warn!(error = %err, "pairing: could not clear the group on disk");
            }
            self.inner.state_tx.send_replace(pairing_state(pairing));
            self.inner
                .token_tx
                .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
        }
    }
}

/// A pairing device is signed in from its first run: the identity is local and
/// there is no account to sign into. `org_id` carries the group once paired.
fn pairing_state(pairing: &crate::pairing::Pairing) -> AuthState {
    AuthState::SignedIn {
        user: AuthUser {
            id: pairing.device_id().to_owned(),
            // There are no emails any more; the field stays for the wire shape.
            email: String::new(),
            name: Some(pairing.name().to_owned()),
        },
        org_id: pairing.group_id(),
    }
}

/// The relay/room token seam: `Auth` IS a [`zeron_rpc::TokenSource`], so the host relay
/// and link cache always dial with a fresh bearer.
#[async_trait::async_trait]
impl zeron_rpc::TokenSource for Auth {
    async fn token(&self) -> Result<String, TokenError> {
        if self.inner.pairing.is_none() && self.inner.config.pairing {
            return Err(TokenError::SignedOut);
        }
        self.access_token().await
    }

    fn subscribe(&self) -> Option<watch::Receiver<u64>> {
        Some(self.inner.token_tx.subscribe())
    }
}

/// The preview tunnel's token seam (`/preview/{group}/ws`).
#[async_trait::async_trait]
impl zeron_preview::signaling::TokenSource for Auth {
    async fn token(&self) -> anyhow::Result<String> {
        Ok(self.access_token().await?)
    }
}
