//! Device identity and pairing crypto — `docs/plans/2026-12-02-device-pairing.md`.
//!
//! No accounts: a device is an Ed25519 signing key plus an X25519 key-agreement
//! key, both generated on first run and kept locally (`device.json`, mode 0600).
//! Its `device_id` is the fingerprint of the signing key, so the relay can name
//! a device without ever holding a secret.
//!
//! Three primitives live here and nothing else does:
//!
//! - [`DeviceIdentity`] — the local key pair, its persistence, and the
//!   short-lived EdDSA relay JWT that authenticates it at the relay.
//! - [`PairingCode`] — the self-signed, self-describing, one-time code device A
//!   shows and device B types. The relay can verify it (so it cannot forge an
//!   owner) but cannot mint one.
//! - [`GroupKey`] / [`WrappedKey`] — the symmetric end-to-end group key and its
//!   X25519 + AES-256-GCM wrapping to a peer's key-agreement key.
//!
//! Everything here is pure and synchronous; callers wrap it.

use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use hkdf::Hkdf;
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey as KexPublicKey, StaticSecret};
use zeroize::Zeroizing;

/// Bumped whenever the code layout or signing domain changes.
pub const CODE_VERSION: u8 = 1;
/// A pairing code is valid for ten minutes (Security model, decided).
pub const CODE_TTL_SECS: i64 = 600;
/// Relay JWTs are short-lived; the plan caps them at five minutes.
pub const RELAY_JWT_TTL_SECS: i64 = 240;

/// Domain separation for the code signature.
const CODE_SIGN_DOMAIN: &[u8] = b"zeron/pair-code/v1";
/// Domain separation for the group-key wrapping KDF and AEAD.
const WRAP_DOMAIN: &[u8] = b"zeron/group-key-wrap/v1";

/// Bytes of a device/group id (hex-encoded on the wire).
pub const ID_LEN: usize = 16;

/// Total wire length of an encoded pairing code.
const CODE_WIRE_LEN: usize = 1 + ID_LEN + ID_LEN + 32 + 32 + 8 + 16 + 64;

/// Device identity / pairing failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingError {
    /// A code, JWT, or file did not parse as the format it claims to be.
    Malformed(String),
    /// A signature did not verify (forged or corrupt input).
    BadSignature,
    /// The code's `expires_at` is in the past.
    Expired,
    /// The code's embedded `device_id` is not the fingerprint of its key.
    IdMismatch,
    /// An audience/version guard rejected otherwise well-formed input.
    Rejected(String),
    /// The relay answered with a non-success status.
    Relay { status: u16, body: String },
    /// Local storage of the device identity failed.
    Io(String),
}

impl std::fmt::Display for PairingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed(what) => write!(f, "malformed pairing data: {what}"),
            Self::BadSignature => write!(f, "pairing signature did not verify"),
            Self::Expired => write!(f, "pairing code expired"),
            Self::IdMismatch => write!(f, "pairing code device id does not match its key"),
            Self::Rejected(why) => write!(f, "pairing rejected: {why}"),
            Self::Relay { status, body } => write!(f, "relay error {status}: {body}"),
            Self::Io(err) => write!(f, "device identity storage: {err}"),
        }
    }
}

impl std::error::Error for PairingError {}

impl From<std::io::Error> for PairingError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

pub type Result<T> = std::result::Result<T, PairingError>;

/// The persisted device key file, relative to the client data directory.
pub const DEVICE_FILE: &str = "device.json";

const DEVICE_FILE_VERSION: u8 = 1;

/// This device's Ed25519 signing key and X25519 key-agreement key.
pub struct DeviceIdentity {
    sign: SigningKey,
    kex: StaticSecret,
    /// Cached fingerprint of `sign`, so ids are borrowed, not re-hashed.
    device_id: String,
}

impl DeviceIdentity {
    /// Generate a fresh identity (first run).
    pub fn generate() -> Self {
        let mut sign_secret = Zeroizing::new([0u8; 32]);
        let mut kex_secret = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(sign_secret.as_mut_slice());
        OsRng.fill_bytes(kex_secret.as_mut_slice());
        let sign = SigningKey::from_bytes(&sign_secret);
        let device_id = hex_encode(&device_fingerprint(&sign.verifying_key().to_bytes()));
        Self {
            sign,
            kex: StaticSecret::from(*kex_secret),
            device_id,
        }
    }

    /// Load `data_dir/device.json`, creating and persisting one if absent.
    pub fn load_or_create(data_dir: &Path) -> Result<Self> {
        if let Some(identity) = Self::load(data_dir)? {
            return Ok(identity);
        }
        let identity = Self::generate();
        identity.save(data_dir)?;
        Ok(identity)
    }

    /// Load an existing identity; `None` when the file is absent.
    pub fn load(data_dir: &Path) -> Result<Option<Self>> {
        let path = device_path(data_dir);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let file: DeviceFile = serde_json::from_slice(&bytes)
            .map_err(|err| PairingError::Malformed(format!("{}: {err}", path.display())))?;
        if file.version != DEVICE_FILE_VERSION {
            return Err(PairingError::Rejected(format!(
                "unsupported device file version {}",
                file.version
            )));
        }
        let sign_secret = fixed::<32>(&base64url_decode(&file.sign_secret)?, "signSecret")?;
        let kex_secret = fixed::<32>(&base64url_decode(&file.kex_secret)?, "kexSecret")?;
        let sign = SigningKey::from_bytes(&sign_secret);
        let identity = Self {
            device_id: hex_encode(&device_fingerprint(&sign.verifying_key().to_bytes())),
            sign,
            kex: StaticSecret::from(kex_secret),
        };
        if identity.device_id() != file.device_id {
            return Err(PairingError::IdMismatch);
        }
        Ok(Some(identity))
    }

    /// Atomically write the identity to `data_dir/device.json` (mode 0600).
    pub fn save(&self, data_dir: &Path) -> Result<()> {
        std::fs::create_dir_all(data_dir)?;
        let file = DeviceFile {
            version: DEVICE_FILE_VERSION,
            device_id: self.device_id().to_owned(),
            sign_secret: base64url_encode(self.sign.as_bytes()),
            kex_secret: base64url_encode(&self.kex.to_bytes()),
        };
        let mut bytes = serde_json::to_vec_pretty(&file)
            .map_err(|err| PairingError::Malformed(format!("serialize device identity: {err}")))?;
        bytes.push(b'\n');

        let path = device_path(data_dir);
        let temp_path = data_dir.join(format!(
            ".{DEVICE_FILE}.tmp-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        let write_result = (|| -> std::io::Result<()> {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut temp = options.open(&temp_path)?;
            std::io::Write::write_all(&mut temp, &bytes)?;
            temp.sync_all()?;
            Ok(())
        })();
        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&temp_path);
            return Err(err.into());
        }
        if let Err(err) = std::fs::rename(&temp_path, &path) {
            let _ = std::fs::remove_file(&temp_path);
            return Err(err.into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }

    /// Hex fingerprint of the signing key — the stable `device_id`.
    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn sign_pub(&self) -> [u8; 32] {
        self.sign.verifying_key().to_bytes()
    }

    pub fn kex_pub(&self) -> [u8; 32] {
        KexPublicKey::from(&self.kex).to_bytes()
    }

    /// Ed25519 signature over `message`.
    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.sign.sign(message).to_bytes()
    }

    /// A short-lived relay JWT: `sub = device_id`, `aud = audience`.
    pub fn relay_jwt(&self, audience: &str, now: i64) -> String {
        let header = base64url_encode(br#"{"alg":"EdDSA","typ":"JWT"}"#);
        let claims = serde_json::json!({
            "sub": self.device_id(),
            "aud": audience,
            "iat": now,
            "exp": now + RELAY_JWT_TTL_SECS,
        });
        let payload = base64url_encode(&serde_json::to_vec(&claims).expect("claims serialize"));
        let signing_input = format!("{header}.{payload}");
        let signature = self.sign(signing_input.as_bytes());
        format!("{signing_input}.{}", base64url_encode(&signature))
    }

    /// Mint a self-signed pairing code for `group_id`, valid `CODE_TTL_SECS`.
    pub fn new_code(&self, group_id: &str, now: i64) -> Result<PairingCode> {
        let group = fixed::<ID_LEN>(&hex_decode(group_id)?, "group_id")?;
        let mut nonce = [0u8; 16];
        OsRng.fill_bytes(&mut nonce);
        let mut code = PairingCode {
            version: CODE_VERSION,
            group_id: group,
            device_id: device_fingerprint(&self.sign_pub()),
            sign_pub: self.sign_pub(),
            kex_pub: self.kex_pub(),
            expires_at: now + CODE_TTL_SECS,
            nonce,
            signature: [0u8; 64],
        };
        code.signature = self.sign(&code.signed_body());
        Ok(code)
    }
}

impl std::fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceIdentity")
            .field("device_id", &self.device_id())
            .finish_non_exhaustive()
    }
}

impl Clone for DeviceIdentity {
    fn clone(&self) -> Self {
        Self {
            sign: self.sign.clone(),
            kex: self.kex.clone(),
            device_id: self.device_id.clone(),
        }
    }
}

/// Two identities are equal iff they publish the same keys.
impl PartialEq for DeviceIdentity {
    fn eq(&self, other: &Self) -> bool {
        self.sign_pub() == other.sign_pub() && self.kex_pub() == other.kex_pub()
    }
}

impl Eq for DeviceIdentity {}

fn device_path(data_dir: &Path) -> PathBuf {
    data_dir.join(DEVICE_FILE)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeviceFile {
    version: u8,
    device_id: String,
    sign_secret: String,
    kex_secret: String,
}

/// A self-signed, self-describing pairing code.
///
/// Wire layout (185 bytes, base32 on screen):
/// `version(1) | group_id(16) | device_id(16) | sign_pub(32) | kex_pub(32) |
///  expires(8, big-endian) | nonce(16) | signature(64)`.
/// The signature covers the domain tag plus every byte before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingCode {
    pub version: u8,
    pub group_id: [u8; ID_LEN],
    pub device_id: [u8; ID_LEN],
    pub sign_pub: [u8; 32],
    pub kex_pub: [u8; 32],
    pub expires_at: i64,
    pub nonce: [u8; 16],
    pub signature: [u8; 64],
}

impl PairingCode {
    /// Display form: lowercase base32, five-character groups joined by `-`.
    pub fn encode(&self) -> String {
        let wire = self.wire_bytes();
        let encoded = base32_encode(&wire);
        encoded
            .as_bytes()
            .chunks(5)
            .map(|chunk| std::str::from_utf8(chunk).expect("base32 is ascii"))
            .collect::<Vec<_>>()
            .join("-")
    }

    /// The code as a picture to scan: an SVG document.
    ///
    /// A pairing code is far too long to read out or type, so it is shown as
    /// a picture too — the other device's camera reads it, and the words are
    /// still there to copy and paste.
    pub fn qr_svg(&self) -> String {
        qr_svg(&self.encode())
    }

    /// Parse a typed code (dashes, spaces, and case are ignored).
    pub fn decode(text: &str) -> Result<Self> {
        let wire = base32_decode(text)?;
        if wire.len() != CODE_WIRE_LEN {
            return Err(PairingError::Malformed(format!(
                "pairing code is {} bytes, expected {CODE_WIRE_LEN}",
                wire.len()
            )));
        }
        let mut at = 0;
        let mut take = |len: usize| {
            let slice = &wire[at..at + len];
            at += len;
            slice
        };

        let version = take(1)[0];
        if version != CODE_VERSION {
            return Err(PairingError::Rejected(format!(
                "unsupported pairing code version {version}"
            )));
        }
        let mut group_id = [0u8; ID_LEN];
        group_id.copy_from_slice(take(ID_LEN));
        let mut device_id = [0u8; ID_LEN];
        device_id.copy_from_slice(take(ID_LEN));
        let mut sign_pub = [0u8; 32];
        sign_pub.copy_from_slice(take(32));
        let mut kex_pub = [0u8; 32];
        kex_pub.copy_from_slice(take(32));
        let mut expires = [0u8; 8];
        expires.copy_from_slice(take(8));
        let mut nonce = [0u8; 16];
        nonce.copy_from_slice(take(16));
        let mut signature = [0u8; 64];
        signature.copy_from_slice(take(64));

        Ok(Self {
            version,
            group_id,
            device_id,
            sign_pub,
            kex_pub,
            expires_at: i64::from_be_bytes(expires),
            nonce,
            signature,
        })
    }

    /// Verify id fingerprint, signature, and expiry against `now`.
    pub fn verify(&self, now: i64) -> Result<()> {
        if self.version != CODE_VERSION {
            return Err(PairingError::Rejected(format!(
                "unsupported pairing code version {}",
                self.version
            )));
        }
        if self.device_id != device_fingerprint(&self.sign_pub) {
            return Err(PairingError::IdMismatch);
        }
        let key =
            VerifyingKey::from_bytes(&self.sign_pub).map_err(|_| PairingError::BadSignature)?;
        key.verify(&self.signed_body(), &Signature::from_bytes(&self.signature))
            .map_err(|_| PairingError::BadSignature)?;
        if now >= self.expires_at {
            return Err(PairingError::Expired);
        }
        Ok(())
    }

    /// Stable opaque id of this exact code (the relay's `claim.code_id`).
    pub fn code_id(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.wire_bytes());
        hex_encode(&hasher.finalize()[..8])
    }

    /// The introducing device's `device_id` as hex.
    pub fn device_id_hex(&self) -> String {
        hex_encode(&self.device_id)
    }

    /// The group id as hex.
    pub fn group_id_hex(&self) -> String {
        hex_encode(&self.group_id)
    }

    /// The bytes the signature covers (`CODE_SIGN_DOMAIN || body`).
    pub(crate) fn signed_body(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(CODE_SIGN_DOMAIN.len() + CODE_WIRE_LEN);
        bytes.extend_from_slice(CODE_SIGN_DOMAIN);
        bytes.extend_from_slice(&self.body_bytes());
        bytes
    }

    /// The unsigned wire body (everything before the signature).
    pub(crate) fn body_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(CODE_WIRE_LEN - 64);
        bytes.push(self.version);
        bytes.extend_from_slice(&self.group_id);
        bytes.extend_from_slice(&self.device_id);
        bytes.extend_from_slice(&self.sign_pub);
        bytes.extend_from_slice(&self.kex_pub);
        bytes.extend_from_slice(&self.expires_at.to_be_bytes());
        bytes.extend_from_slice(&self.nonce);
        bytes
    }

    /// The full wire bytes (`body || signature`).
    fn wire_bytes(&self) -> Vec<u8> {
        let mut bytes = self.body_bytes();
        bytes.extend_from_slice(&self.signature);
        bytes
    }
}

/// The symmetric 32-byte key a group's sync payloads are encrypted with.
#[derive(Clone, PartialEq, Eq)]
pub struct GroupKey([u8; 32]);

impl GroupKey {
    /// A fresh random key (the first device in a group makes one).
    pub fn random() -> Self {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        Self(bytes)
    }

    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Wrap this key to `recipient_kex_pub` (X25519 + AES-256-GCM).
    pub fn wrap_to(&self, recipient_kex_pub: &[u8; 32]) -> Result<WrappedKey> {
        let mut ephemeral_secret = Zeroizing::new([0u8; 32]);
        OsRng.fill_bytes(ephemeral_secret.as_mut_slice());
        let ephemeral = StaticSecret::from(*ephemeral_secret);
        let ephemeral_pub = KexPublicKey::from(&ephemeral);
        let recipient = KexPublicKey::from(*recipient_kex_pub);
        let shared = ephemeral.diffie_hellman(&recipient);

        let key = wrapping_key(shared.as_bytes(), ephemeral_pub.as_bytes(), recipient_kex_pub);
        let mut nonce = [0u8; 12];
        OsRng.fill_bytes(&mut nonce);

        let cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|_| PairingError::Rejected("invalid wrapping key length".into()))?;
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &self.0,
                    aad: WRAP_DOMAIN,
                },
            )
            .map_err(|_| PairingError::Rejected("group key did not wrap".into()))?;

        Ok(WrappedKey {
            epk: ephemeral_pub.as_bytes().to_vec(),
            nonce: nonce.to_vec(),
            ciphertext,
        })
    }
}

impl std::fmt::Debug for GroupKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GroupKey(<redacted>)")
    }
}

/// A group key encrypted to one recipient's key-agreement key.
///
/// Serialized as hex strings in camelCase JSON, the same shape the relay and
/// every other client see. The relay never inspects it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrappedKey {
    /// Ephemeral X25519 public key of the wrapper.
    pub epk: Vec<u8>,
    pub nonce: Vec<u8>,
    pub ciphertext: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WrappedKeyWire {
    epk: String,
    nonce: String,
    ciphertext: String,
}

impl Serialize for WrappedKey {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        WrappedKeyWire {
            epk: hex_encode(&self.epk),
            nonce: hex_encode(&self.nonce),
            ciphertext: hex_encode(&self.ciphertext),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for WrappedKey {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let wire = WrappedKeyWire::deserialize(deserializer)?;
        let decode = |value: &str, field: &str| {
            hex_decode(value).map_err(|_| serde::de::Error::custom(format!("{field} is not hex")))
        };
        Ok(Self {
            epk: decode(&wire.epk, "epk")?,
            nonce: decode(&wire.nonce, "nonce")?,
            ciphertext: decode(&wire.ciphertext, "ciphertext")?,
        })
    }
}

impl WrappedKey {
    /// Unwrap with the recipient's identity; fails for any other device.
    pub fn unwrap_with(&self, identity: &DeviceIdentity) -> Result<GroupKey> {
        let ephemeral_pub = fixed::<32>(&self.epk, "epk")?;
        let nonce = fixed::<12>(&self.nonce, "nonce")?;
        if self.ciphertext.len() != 32 + 16 {
            return Err(PairingError::Malformed("wrapped key length".into()));
        }

        let shared = identity
            .kex
            .diffie_hellman(&KexPublicKey::from(ephemeral_pub));
        let key = wrapping_key(shared.as_bytes(), &ephemeral_pub, &identity.kex_pub());
        let cipher = Aes256Gcm::new_from_slice(&key)
            .map_err(|_| PairingError::Rejected("invalid wrapping key length".into()))?;
        let plaintext = cipher
            .decrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &self.ciphertext,
                    aad: WRAP_DOMAIN,
                },
            )
            .map_err(|_| PairingError::BadSignature)?;
        let bytes = fixed::<32>(&plaintext, "group key")?;
        Ok(GroupKey(bytes))
    }
}

/// HKDF-SHA256 over the ECDH secret, bound to the ephemeral and recipient keys.
fn wrapping_key(shared: &[u8; 32], ephemeral_pub: &[u8; 32], recipient_pub: &[u8; 32]) -> [u8; 32] {
    let hkdf = Hkdf::<Sha256>::new(Some(WRAP_DOMAIN), shared);
    let mut info = [0u8; 64];
    info[..32].copy_from_slice(ephemeral_pub);
    info[32..].copy_from_slice(recipient_pub);
    let mut okm = [0u8; 32];
    hkdf.expand(&info, &mut okm)
        .expect("32 bytes is within HKDF-SHA256's limit");
    okm
}

/// Verify a relay JWT and return its `sub` (the device id).
pub fn verify_relay_jwt(
    token: &str,
    sign_pub: &[u8; 32],
    audience: &str,
    now: i64,
) -> Result<String> {
    let mut segments = token.split('.');
    let (Some(header_segment), Some(payload_segment), Some(signature_segment), None) = (
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    ) else {
        return Err(PairingError::Malformed("relay JWT segments".into()));
    };

    let header: serde_json::Value = serde_json::from_slice(&base64url_decode(header_segment)?)
        .map_err(|err| PairingError::Malformed(format!("relay JWT header: {err}")))?;
    if header.get("alg").and_then(|alg| alg.as_str()) != Some("EdDSA") {
        return Err(PairingError::Rejected("relay JWT alg".into()));
    }

    let claims: serde_json::Value = serde_json::from_slice(&base64url_decode(payload_segment)?)
        .map_err(|err| PairingError::Malformed(format!("relay JWT claims: {err}")))?;

    let key = VerifyingKey::from_bytes(sign_pub).map_err(|_| PairingError::BadSignature)?;
    let signature = fixed::<64>(&base64url_decode(signature_segment)?, "relay JWT signature")?;
    let signing_input = format!("{header_segment}.{payload_segment}");
    key.verify(signing_input.as_bytes(), &Signature::from_bytes(&signature))
        .map_err(|_| PairingError::BadSignature)?;

    if claims.get("aud").and_then(|aud| aud.as_str()) != Some(audience) {
        return Err(PairingError::Rejected("relay JWT audience".into()));
    }
    let exp = claims
        .get("exp")
        .and_then(serde_json::Value::as_i64)
        .ok_or_else(|| PairingError::Malformed("relay JWT exp".into()))?;
    if now >= exp {
        return Err(PairingError::Expired);
    }
    claims
        .get("sub")
        .and_then(|sub| sub.as_str())
        .map(str::to_owned)
        .ok_or_else(|| PairingError::Malformed("relay JWT sub".into()))
}

/// `device_id` = hex of the first 16 bytes of `sha256(sign_pub)`.
pub fn device_fingerprint(sign_pub: &[u8; 32]) -> [u8; ID_LEN] {
    let digest = Sha256::digest(sign_pub);
    let mut id = [0u8; ID_LEN];
    id.copy_from_slice(&digest[..ID_LEN]);
    id
}

// --- relay API (`POST /pair/*`, `GET /pair/*`) ----------------------------
//
// The client half of docs/plans/2026-12-02-device-pairing.md's "API". Every
// call authenticates with a fresh short-lived relay JWT; the relay verifies it
// against the device's published signing key.

/// The relay's `aud` claim; both sides hard-code it.
pub const RELAY_AUDIENCE: &str = "relay";

fn relay_endpoint(relay_url: &str, path: &str) -> String {
    format!("{}/{path}", relay_url.trim_end_matches('/'))
}

fn relay_now() -> i64 {
    chrono::Utc::now().timestamp()
}

async fn relay_check(response: reqwest::Response) -> Result<reqwest::Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response.text().await.unwrap_or_default();
    Err(PairingError::Relay {
        status: status.as_u16(),
        body,
    })
}

fn relay_net(err: reqwest::Error) -> PairingError {
    PairingError::Rejected(format!("relay unreachable: {err}"))
}

async fn run_pairing<F, T>(fut: F) -> Result<T>
where
    F: std::future::Future<Output = Result<T>> + Send + 'static,
    T: Send + 'static,
{
    match crate::runtime::shared().spawn(fut).await {
        Ok(result) => result,
        Err(err) if err.is_cancelled() => Err(PairingError::Rejected("pairing task cancelled".into())),
        Err(err) => Err(PairingError::Io(format!("pairing task panicked: {err}"))),
    }
}

/// A claim the relay accepted; the owner still has to approve it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimReceipt {
    pub claim_id: String,
    pub expires_at: i64,
    #[serde(default)]
    pub status: Option<String>,
}

/// A claim waiting on this device's decision.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingClaim {
    pub claim_id: String,
    /// The joiner's device id.
    pub device_id: String,
    pub sign_pub: String,
    pub kex_pub: String,
    #[serde(default)]
    pub name: Option<String>,
    /// The joiner's group key wrapped to this device, if it sent one.
    #[serde(default)]
    pub wrapped_key: Option<WrappedKey>,
    #[serde(default)]
    pub group_id: Option<String>,
    pub created_at: i64,
    pub expires_at: i64,
}

/// One device sharing a group with the caller.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Peer {
    pub device_id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub last_seen: Option<i64>,
    #[serde(default)]
    pub groups: Vec<String>,
}

/// The caller's membership as the relay sees it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Peers {
    pub device_id: String,
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(default)]
    pub peers: Vec<Peer>,
}

/// A member the surviving group keeps, with the key material needed to re-wrap.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupMember {
    pub device_id: String,
    pub kex_pub: String,
    #[serde(default)]
    pub name: Option<String>,
}

/// The result of approving a claim: the surviving group and its members.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Approval {
    pub group_id: String,
    #[serde(default)]
    pub group_ids: Vec<String>,
    #[serde(default)]
    pub members: Vec<GroupMember>,
}

/// The result of revoking a device: everyone the caller must re-key.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Revocation {
    pub revoked: String,
    #[serde(default)]
    pub group_ids: Vec<String>,
    #[serde(default)]
    pub members: Vec<GroupMember>,
}

#[derive(Deserialize)]
struct PendingReply {
    #[serde(default)]
    claims: Vec<PendingClaim>,
}

/// Device B presents a pairing code and its own public keys.
pub async fn claim(
    relay_url: &str,
    code: &PairingCode,
    device: &DeviceIdentity,
    wrapped_key: Option<&WrappedKey>,
    name: Option<&str>,
) -> Result<ClaimReceipt> {
    let url = relay_endpoint(relay_url, "pair/claim");
    let body = serde_json::json!({
        "code": code.encode(),
        "device_id": device.device_id(),
        "sign_pub": hex_encode(&device.sign_pub()),
        "kex_pub": hex_encode(&device.kex_pub()),
        "name": name,
        "wrapped_key": wrapped_key,
    });
    run_pairing(async move {
        let response = crate::auth::http()
            .post(url)
            .json(&body)
            .send()
            .await
            .map_err(relay_net)?;
        let response = relay_check(response).await?;
        response.json().await.map_err(relay_net)
    })
    .await
}

/// Claims addressed to this device, oldest first.
pub async fn pending(relay_url: &str, device: &DeviceIdentity) -> Result<Vec<PendingClaim>> {
    let url = relay_endpoint(relay_url, "pair/pending");
    let token = device.relay_jwt(RELAY_AUDIENCE, relay_now());
    run_pairing(async move {
        let response = crate::auth::http()
            .get(url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(relay_net)?;
        let reply: PendingReply = relay_check(response)
            .await?
            .json()
            .await
            .map_err(relay_net)?;
        Ok(reply.claims)
    })
    .await
}

/// Approve a claim; `group_id` is the caller's group, or a fresh id, and
/// `name` is the name this device goes by (the relay keeps it for the group).
pub async fn approve(
    relay_url: &str,
    device: &DeviceIdentity,
    claim_id: &str,
    group_id: &str,
    name: Option<&str>,
) -> Result<Approval> {
    let url = relay_endpoint(relay_url, "pair/approve");
    let token = device.relay_jwt(RELAY_AUDIENCE, relay_now());
    let body = serde_json::json!({ "claim_id": claim_id, "group_id": group_id, "name": name });
    run_pairing(async move {
        let response = crate::auth::http()
            .post(url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(relay_net)?;
        relay_check(response).await?.json().await.map_err(relay_net)
    })
    .await
}

/// Reject a claim without granting membership.
pub async fn reject(relay_url: &str, device: &DeviceIdentity, claim_id: &str) -> Result<()> {
    let url = relay_endpoint(relay_url, "pair/reject");
    let token = device.relay_jwt(RELAY_AUDIENCE, relay_now());
    let body = serde_json::json!({ "claim_id": claim_id });
    run_pairing(async move {
        let response = crate::auth::http()
            .post(url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(relay_net)?;
        relay_check(response).await?;
        Ok(())
    })
    .await
}

/// The name the group's other devices see this device by.
///
/// The relay keeps the name it shows, so a rename has to reach it: the other
/// devices read the peers list, not each other.
pub async fn set_name(relay_url: &str, device: &DeviceIdentity, name: &str) -> Result<()> {
    let url = relay_endpoint(relay_url, "pair/name");
    let token = device.relay_jwt(RELAY_AUDIENCE, relay_now());
    let body = serde_json::json!({ "name": name });
    run_pairing(async move {
        let response = crate::auth::http()
            .post(url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(relay_net)?;
        relay_check(response).await?;
        Ok(())
    })
    .await
}

/// Every device sharing a group with this one.
pub async fn peers(relay_url: &str, device: &DeviceIdentity) -> Result<Peers> {
    let url = relay_endpoint(relay_url, "pair/peers");
    let token = device.relay_jwt(RELAY_AUDIENCE, relay_now());
    run_pairing(async move {
        let response = crate::auth::http()
            .get(url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(relay_net)?;
        relay_check(response).await?.json().await.map_err(relay_net)
    })
    .await
}

/// Remove a device from every shared group.
///
/// The answer names the remaining members: the caller generates a new group key
/// and wraps it to each of them (the relay never holds one).
pub async fn revoke(
    relay_url: &str,
    device: &DeviceIdentity,
    target: &str,
) -> Result<Revocation> {
    let url = relay_endpoint(relay_url, "pair/revoke");
    let token = device.relay_jwt(RELAY_AUDIENCE, relay_now());
    let body = serde_json::json!({ "device_id": target });
    run_pairing(async move {
        let response = crate::auth::http()
            .post(url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(relay_net)?;
        relay_check(response).await?.json().await.map_err(relay_net)
    })
    .await
}
/// A group key another member wrapped for this device.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyDelivery {
    pub group_id: String,
    pub wrapped_key: WrappedKey,
    pub created_at: i64,
}

#[derive(Deserialize)]
struct DeliveriesReply {
    #[serde(default)]
    deliveries: Vec<KeyDelivery>,
}

/// Deliver wrapped group keys to members of a group this device is in.
///
/// The relay stores ciphertext only and hands each delivery over once. The
/// caller wraps a freshly generated key to every remaining member after a
/// pairing or a revocation; no key ever leaves the devices unwrapped.
pub async fn deliver_keys(
    relay_url: &str,
    device: &DeviceIdentity,
    group_id: &str,
    deliveries: &[(String, WrappedKey)],
) -> Result<()> {
    let url = relay_endpoint(relay_url, "pair/key");
    let token = device.relay_jwt(RELAY_AUDIENCE, relay_now());
    let entries: Vec<serde_json::Value> = deliveries
        .iter()
        .map(|(target, wrapped)| {
            serde_json::json!({ "device_id": target, "wrapped_key": wrapped })
        })
        .collect();
    let body = serde_json::json!({ "group_id": group_id, "deliveries": entries });
    run_pairing(async move {
        let response = crate::auth::http()
            .post(url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map_err(relay_net)?;
        relay_check(response).await?;
        Ok(())
    })
    .await
}

/// Wrapped keys waiting for this device (each handed over once).
pub async fn fetch_keys(relay_url: &str, device: &DeviceIdentity) -> Result<Vec<KeyDelivery>> {
    let url = relay_endpoint(relay_url, "pair/keys");
    let token = device.relay_jwt(RELAY_AUDIENCE, relay_now());
    run_pairing(async move {
        let response = crate::auth::http()
            .get(url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(relay_net)?;
        let reply: DeliveriesReply = relay_check(response)
            .await?
            .json()
            .await
            .map_err(relay_net)?;
        Ok(reply.deliveries)
    })
    .await
}

/// Copy `bytes` into a fixed-size array, or fail as malformed.
fn fixed<const N: usize>(bytes: &[u8], what: &str) -> Result<[u8; N]> {
    let array = <[u8; N]>::try_from(bytes)
        .map_err(|_| PairingError::Malformed(format!("{what} is {} bytes, expected {N}", bytes.len())))?;
    Ok(array)
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    out
}

pub(crate) fn hex_decode(text: &str) -> Result<Vec<u8>> {
    let bytes = text.as_bytes();
    if bytes.len() % 2 != 0 {
        return Err(PairingError::Malformed(format!(
            "hex string has an odd length ({})",
            bytes.len()
        )));
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        let high = hex_value(pair[0])
            .ok_or_else(|| PairingError::Malformed("hex digit".into()))?;
        let low = hex_value(pair[1])
            .ok_or_else(|| PairingError::Malformed("hex digit".into()))?;
        out.push((high << 4) | low);
    }
    Ok(out)
}

fn hex_value(byte: u8) -> Option<u8> {
    Some(match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => return None,
    })
}

const BASE32_ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// `text` as a QR code, as an SVG document.
///
/// The code is long (a pairing code carries its own keys), so the picture is
/// drawn with the quiet zone a scanner needs. It keeps its own colours —
/// dark modules on a light ground — whatever the theme is: a scanner reads
/// the picture, not the app's ink.
fn qr_svg(text: &str) -> String {
    let code = qrcode::QrCode::new(text).expect("a pairing code fits in a QR code");
    let image = code
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(296, 296)
        .quiet_zone(true)
        .build();
    // The renderer writes an XML prologue; a document that draws as one does
    // not want it.
    let document = image.trim();
    document
        .get(document.find("<svg").unwrap_or(0)..)
        .unwrap_or(document)
        .to_owned()
}

/// RFC 4648 base32, lowercase, unpadded.
pub(crate) fn base32_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 8 / 5 + 1);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for &byte in bytes {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(BASE32_ALPHABET[((buffer >> bits) & 0x1f) as usize] as char);
        }
        buffer &= (1u32 << bits) - 1;
    }
    if bits > 0 {
        out.push(BASE32_ALPHABET[((buffer << (5 - bits)) & 0x1f) as usize] as char);
    }
    out
}

pub(crate) fn base32_decode(text: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 5 / 8);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for byte in text.bytes() {
        if byte == b'-' || byte.is_ascii_whitespace() {
            continue;
        }
        let lower = byte.to_ascii_lowercase();
        let value = match lower {
            b'a'..=b'z' => lower - b'a',
            b'2'..=b'7' => lower - b'2' + 26,
            _ => {
                return Err(PairingError::Malformed(format!(
                    "base32 digit {:?}",
                    byte as char
                )));
            }
        };
        buffer = (buffer << 5) | u32::from(value);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1u32 << bits) - 1;
        }
    }
    if bits >= 5 {
        return Err(PairingError::Malformed("base32 trailing bits".into()));
    }
    if buffer != 0 {
        return Err(PairingError::Malformed("base32 non-zero padding".into()));
    }
    Ok(out)
}

const BASE64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Unpadded base64url (JWT segments).
pub(crate) fn base64url_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map(u32::from);
        let b2 = chunk.get(2).copied().map(u32::from);
        out.push(BASE64URL_ALPHABET[(b0 >> 2) as usize] as char);
        out.push(BASE64URL_ALPHABET[(((b0 & 0x03) << 4) | (b1.unwrap_or(0) >> 4)) as usize] as char);
        if let Some(b1) = b1 {
            out.push(BASE64URL_ALPHABET[(((b1 & 0x0f) << 2) | (b2.unwrap_or(0) >> 6)) as usize] as char);
        }
        if let Some(b2) = b2 {
            out.push(BASE64URL_ALPHABET[(b2 & 0x3f) as usize] as char);
        }
    }
    out
}

pub(crate) fn base64url_decode(text: &str) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for byte in text.bytes() {
        if byte == b'=' {
            break;
        }
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => {
                return Err(PairingError::Malformed(format!(
                    "base64url digit {:?}",
                    byte as char
                )));
            }
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1u32 << bits) - 1;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn identity() -> DeviceIdentity {
        DeviceIdentity::generate()
    }

    fn temp_dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    // --- encodings -------------------------------------------------------

    #[test]
    fn base32_matches_rfc4648_vectors() {
        assert_eq!(base32_encode(b""), "");
        assert_eq!(base32_encode(b"f"), "my");
        assert_eq!(base32_encode(b"fo"), "mzxq");
        assert_eq!(base32_encode(b"foo"), "mzxw6");
        assert_eq!(base32_encode(b"foobar"), "mzxw6ytboi");
        assert_eq!(base32_decode("mzxw6ytboi").unwrap(), b"foobar");
        assert_eq!(base32_decode("MZXW6YTBOI").unwrap(), b"foobar");
        assert!(base32_decode("mzxw6ytb0").is_err(), "0 is not base32");
    }

    #[test]
    fn hex_round_trips_and_rejects_odd_input() {
        assert_eq!(hex_encode(&[0x00, 0xff, 0x1a]), "00ff1a");
        assert_eq!(hex_decode("00ff1a").unwrap(), vec![0x00, 0xff, 0x1a]);
        assert_eq!(hex_decode("00FF1A").unwrap(), vec![0x00, 0xff, 0x1a]);
        assert!(hex_decode("abc").is_err());
        assert!(hex_decode("zz").is_err());
    }

    // --- device identity -------------------------------------------------

    #[test]
    fn device_id_is_the_signing_key_fingerprint() {
        let device = identity();
        let expected = hex_encode(&device_fingerprint(&device.sign_pub()));
        assert_eq!(device.device_id(), expected);
        assert_eq!(device.device_id().len(), ID_LEN * 2);
        assert_ne!(identity().device_id(), device.device_id());
    }

    #[test]
    fn identity_round_trips_through_disk_private() {
        let dir = temp_dir();
        let device = identity();
        device.save(dir.path()).unwrap();

        let path = dir.path().join(DEVICE_FILE);
        let loaded = DeviceIdentity::load(dir.path()).unwrap().unwrap();
        assert_eq!(loaded.device_id(), device.device_id());
        assert_eq!(loaded.sign_pub(), device.sign_pub());
        assert_eq!(loaded.kex_pub(), device.kex_pub());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "private key file is 0600");
        }
    }

    #[test]
    fn load_or_create_is_stable_across_calls() {
        let dir = temp_dir();
        let first = DeviceIdentity::load_or_create(dir.path()).unwrap();
        let second = DeviceIdentity::load_or_create(dir.path()).unwrap();
        assert_eq!(first.device_id(), second.device_id());
        assert!(dir.path().join(DEVICE_FILE).is_file());
    }

    #[test]
    fn corrupt_device_file_is_an_error_not_a_new_identity() {
        let dir = temp_dir();
        std::fs::write(dir.path().join(DEVICE_FILE), b"{not json").unwrap();
        assert!(DeviceIdentity::load(dir.path()).is_err());
        assert!(DeviceIdentity::load_or_create(dir.path()).is_err());
    }

    #[test]
    fn signing_is_verifiable_by_the_published_key() {
        let device = identity();
        let message = b"hello";
        let signature = device.sign(message);
        let key = VerifyingKey::from_bytes(&device.sign_pub()).unwrap();
        assert!(key.verify(message, &Signature::from_bytes(&signature)).is_ok());
        assert!(key.verify(b"other", &Signature::from_bytes(&signature)).is_err());
    }

    // --- pairing code ----------------------------------------------------

    #[test]
    fn code_round_trips_through_its_display_form() {
        let device = identity();
        let group = hex_encode(&[7u8; ID_LEN]);
        let code = device.new_code(&group, 1_000).unwrap();
        let text = code.encode();

        assert!(text.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
        assert!(text.contains('-'), "display form is grouped for transcription");
        assert_eq!(PairingCode::decode(&text).unwrap(), code);

        // Typed back with spaces, uppercase, and no dashes.
        let retyped = text.to_uppercase().replace('-', " ");
        assert_eq!(PairingCode::decode(&retyped).unwrap(), code);
    }

    #[test]
    fn code_carries_the_owner_and_expiry() {
        let device = identity();
        let group = hex_encode(&[3u8; ID_LEN]);
        let code = device.new_code(&group, 5_000).unwrap();

        assert_eq!(code.version, CODE_VERSION);
        assert_eq!(code.device_id_hex(), device.device_id());
        assert_eq!(code.group_id_hex(), group);
        assert_eq!(code.sign_pub, device.sign_pub());
        assert_eq!(code.kex_pub, device.kex_pub());
        assert_eq!(code.expires_at, 5_000 + CODE_TTL_SECS);
        assert_eq!(code.verify(5_000), Ok(()));
        assert_eq!(code.verify(5_000 + CODE_TTL_SECS), Err(PairingError::Expired));
    }

    #[test]
    fn two_codes_for_the_same_group_differ_by_nonce() {
        let device = identity();
        let group = hex_encode(&[1u8; ID_LEN]);
        let first = device.new_code(&group, 0).unwrap();
        let second = device.new_code(&group, 0).unwrap();
        assert_ne!(first.nonce, second.nonce);
        assert_ne!(first.encode(), second.encode());
    }

    #[test]
    fn a_tampered_code_fails_verification() {
        let device = identity();
        let group = hex_encode(&[9u8; ID_LEN]);
        let mut code = device.new_code(&group, 0).unwrap();

        // Extend the expiry: the signature no longer covers the body.
        code.expires_at += 10_000;
        assert_eq!(code.verify(0), Err(PairingError::BadSignature));

        // Swap in somebody else's key without re-signing.
        let mut forged = device.new_code(&group, 0).unwrap();
        forged.kex_pub = identity().kex_pub();
        assert_eq!(forged.verify(0), Err(PairingError::BadSignature));
    }

    #[test]
    fn a_code_whose_id_does_not_match_its_key_is_rejected() {
        // A relay could try to relabel a valid code with another device id.
        let device = identity();
        let group = hex_encode(&[2u8; ID_LEN]);
        let mut code = device.new_code(&group, 0).unwrap();
        code.device_id = device_fingerprint(&identity().sign_pub());
        // Even with a matching re-signature the id must track the key.
        let body = code.signed_body();
        code.signature = device.sign(&body);
        assert_eq!(code.verify(0), Err(PairingError::IdMismatch));
    }

    #[test]
    fn malformed_codes_are_reported_as_malformed() {
        assert!(matches!(PairingCode::decode(""), Err(PairingError::Malformed(_))));
        assert!(matches!(
            PairingCode::decode("not a code"),
            Err(PairingError::Malformed(_))
        ));
        // Right alphabet, wrong length.
        assert!(matches!(
            PairingCode::decode(&"mzxw6".repeat(4)),
            Err(PairingError::Malformed(_))
        ));
    }

    #[test]
    fn code_id_is_stable_and_code_specific() {
        let device = identity();
        let group = hex_encode(&[4u8; ID_LEN]);
        let code = device.new_code(&group, 0).unwrap();
        assert_eq!(code.code_id(), code.clone().code_id());
        assert_eq!(code.code_id().len(), 16);
        assert_ne!(code.code_id(), device.new_code(&group, 0).unwrap().code_id());
    }

    // --- group key wrapping ---------------------------------------------

    #[test]
    fn group_key_wraps_to_a_peer_and_unwraps_there() {
        let alice = identity();
        let bob = identity();
        let key = GroupKey::random();

        let wrapped = key.wrap_to(&bob.kex_pub()).unwrap();
        assert_eq!(wrapped.epk.len(), 32);
        assert_eq!(wrapped.nonce.len(), 12);
        assert_eq!(wrapped.ciphertext.len(), 32 + 16, "key plus GCM tag");

        let unwrapped = wrapped.unwrap_with(&bob).unwrap();
        assert_eq!(unwrapped.as_bytes(), key.as_bytes());
        // Alice wrapping to Bob is not readable by a third device.
        assert!(wrapped.unwrap_with(&alice).is_err());
    }

    #[test]
    fn wrapping_is_randomised() {
        let bob = identity();
        let key = GroupKey::random();
        let first = key.wrap_to(&bob.kex_pub()).unwrap();
        let second = key.wrap_to(&bob.kex_pub()).unwrap();
        assert_ne!(first.epk, second.epk);
        assert_ne!(first.ciphertext, second.ciphertext);
        assert_eq!(
            first.unwrap_with(&bob).unwrap().as_bytes(),
            second.unwrap_with(&bob).unwrap().as_bytes()
        );
    }

    #[test]
    fn a_corrupted_wrapped_key_does_not_unwrap() {
        let bob = identity();
        let key = GroupKey::random();
        let mut wrapped = key.wrap_to(&bob.kex_pub()).unwrap();
        wrapped.ciphertext[0] ^= 0xff;
        assert!(wrapped.unwrap_with(&bob).is_err());

        let mut wrapped = key.wrap_to(&bob.kex_pub()).unwrap();
        wrapped.epk[0] ^= 0x01;
        assert!(wrapped.unwrap_with(&bob).is_err());
    }

    #[test]
    fn wrapped_key_serializes_as_camel_case_json() {
        let bob = identity();
        let wrapped = GroupKey::random().wrap_to(&bob.kex_pub()).unwrap();
        let json: serde_json::Value = serde_json::to_value(&wrapped).unwrap();
        assert!(json.get("ciphertext").is_some());
        assert!(json.get("nonce").is_some());
        assert!(json.get("epk").is_some());
        let back: WrappedKey = serde_json::from_value(json).unwrap();
        assert_eq!(wrapped, back);
    }

    // --- relay JWT -------------------------------------------------------

    #[test]
    fn relay_jwt_verifies_and_names_the_device() {
        let device = identity();
        let token = device.relay_jwt("relay", 1_000);
        assert_eq!(token.split('.').count(), 3);
        let sub = verify_relay_jwt(&token, &device.sign_pub(), "relay", 1_000).unwrap();
        assert_eq!(sub, device.device_id());

        // Wrong audience, wrong key, and expiry are all rejected.
        assert!(verify_relay_jwt(&token, &device.sign_pub(), "other", 1_000).is_err());
        assert!(verify_relay_jwt(&token, &identity().sign_pub(), "relay", 1_000).is_err());
        assert!(verify_relay_jwt(&token, &device.sign_pub(), "relay", 100_000).is_err());
        assert!(verify_relay_jwt("nope", &device.sign_pub(), "relay", 0).is_err());
    }

    #[test]
    fn relay_jwt_is_short_lived_and_tamper_evident() {
        let device = identity();
        let token = device.relay_jwt("relay", 1_000);
        assert!(
            verify_relay_jwt(
                &token,
                &device.sign_pub(),
                "relay",
                1_000 + RELAY_JWT_TTL_SECS - 1
            )
            .is_ok()
        );

        let mut parts: Vec<String> = token.split('.').map(str::to_owned).collect();
        parts[1] = base64url_encode(br#"{"sub":"someone","aud":"relay","exp":9999999999}"#);
        assert!(verify_relay_jwt(&parts.join("."), &device.sign_pub(), "relay", 1_000).is_err());
    }

    // --- relay client -----------------------------------------------------

    #[derive(Debug)]
    struct Recorded {
        method: String,
        path: String,
        body: String,
        authorization: Option<String>,
    }

    fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack.windows(needle.len()).position(|w| w == needle)
    }

    /// A one-response-per-path HTTP mock that records what the client sent.
    async fn mock_relay(
        routes: Vec<(&'static str, u16, &'static str)>,
    ) -> (String, Arc<Mutex<Vec<Recorded>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let log = recorded.clone();
        let routes: Vec<(String, u16, String)> = routes
            .into_iter()
            .map(|(path, status, body)| (path.to_owned(), status, body.to_owned()))
            .collect();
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
                    let (mut method, mut path, mut authorization, mut content_length) =
                        (String::new(), String::new(), None, 0usize);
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
                                match key.trim().to_ascii_lowercase().as_str() {
                                    "content-length" => {
                                        content_length = value.trim().parse().unwrap_or(0)
                                    }
                                    "authorization" => {
                                        authorization = Some(value.trim().to_owned())
                                    }
                                    _ => {}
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
                    crate::lock(&log).push(Recorded {
                        method,
                        path: path.clone(),
                        body,
                        authorization,
                    });
                    let (status, reply) = routes
                        .iter()
                        .find(|(route, _, _)| *route == path)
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn claim_posts_the_code_and_this_devices_keys() {
        let (relay, recorded) = mock_relay(vec![(
            "/pair/claim",
            202,
            r#"{"claimId":"ab12","expiresAt":1700000600,"status":"pending"}"#,
        )])
        .await;
        let owner = identity();
        let joiner = identity();
        let group = hex_encode(&[5u8; ID_LEN]);
        let code = owner.new_code(&group, relay_now()).unwrap();
        let wrapped = GroupKey::random().wrap_to(&owner.kex_pub()).unwrap();

        let receipt = claim(&relay, &code, &joiner, Some(&wrapped), Some("Pixel"))
            .await
            .unwrap();
        assert_eq!(receipt.claim_id, "ab12");
        assert_eq!(receipt.expires_at, 1_700_000_600);

        let sent = crate::lock(&recorded).pop().unwrap();
        assert_eq!(sent.method, "POST");
        assert_eq!(sent.path, "/pair/claim");
        let body: serde_json::Value = serde_json::from_str(&sent.body).unwrap();
        assert_eq!(body["code"], code.encode());
        assert_eq!(body["device_id"], joiner.device_id());
        assert_eq!(body["sign_pub"], hex_encode(&joiner.sign_pub()));
        assert_eq!(body["kex_pub"], hex_encode(&joiner.kex_pub()));
        assert_eq!(body["name"], "Pixel");
        assert_eq!(
            body["wrapped_key"]["epk"],
            hex_encode(&wrapped.epk).as_str(),
            "keys travel as hex"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pending_authenticates_with_a_fresh_relay_jwt() {
        let (relay, recorded) = mock_relay(vec![(
            "/pair/pending",
            200,
            r#"{"claims":[{"claimId":"c1","deviceId":"d1","signPub":"aa","kexPub":"bb","name":"phone","wrappedKey":{"epk":"00","nonce":"01","ciphertext":"02"},"groupId":"33","createdAt":5,"expiresAt":9}]}"#,
        )])
        .await;
        let device = identity();
        let claims = pending(&relay, &device).await.unwrap();
        assert_eq!(claims.len(), 1);
        assert_eq!(claims[0].claim_id, "c1");
        assert_eq!(claims[0].name.as_deref(), Some("phone"));
        assert_eq!(claims[0].wrapped_key.as_ref().unwrap().nonce, vec![0x01]);
        assert_eq!(claims[0].group_id.as_deref(), Some("33"));

        let sent = crate::lock(&recorded).pop().unwrap();
        assert_eq!(sent.method, "GET");
        let header = sent.authorization.unwrap();
        let token = header.strip_prefix("Bearer ").unwrap();
        assert_eq!(
            verify_relay_jwt(token, &device.sign_pub(), RELAY_AUDIENCE, relay_now()).unwrap(),
            device.device_id()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn approve_reject_and_revoke_round_trip() {
        let (relay, recorded) = mock_relay(vec![
            (
                "/pair/approve",
                200,
                r#"{"groupId":"2222","groupIds":["2222"],"members":[{"deviceId":"a","kexPub":"aa","name":"A"}]}"#,
            ),
            ("/pair/reject", 204, ""),
            (
                "/pair/revoke",
                200,
                r#"{"revoked":"a","groupIds":["2222"],"members":[{"deviceId":"b","kexPub":"bb"}]}"#,
            ),
        ])
        .await;
        let device = identity();

        let approval = approve(&relay, &device, "c1", "2222", Some("Ada's Mac"))
            .await
            .unwrap();
        assert_eq!(approval.group_id, "2222");
        assert_eq!(approval.members[0].device_id, "a");

        reject(&relay, &device, "c1").await.unwrap();

        let revocation = revoke(&relay, &device, "a").await.unwrap();
        assert_eq!(revocation.revoked, "a");
        assert_eq!(revocation.members[0].kex_pub, "bb");

        let sent = crate::lock(&recorded);
        assert_eq!(sent.len(), 3);
        assert_eq!(sent[0].method, "POST");
        let approve_body: serde_json::Value = serde_json::from_str(&sent[0].body).unwrap();
        assert_eq!(approve_body["claim_id"], "c1");
        assert_eq!(approve_body["group_id"], "2222");
        let revoke_body: serde_json::Value = serde_json::from_str(&sent[2].body).unwrap();
        assert_eq!(revoke_body["device_id"], "a");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn peers_parses_the_relay_view() {
        let (relay, _recorded) = mock_relay(vec![(
            "/pair/peers",
            200,
            r#"{"deviceId":"me","groups":["2222"],"peers":[{"deviceId":"you","name":"Mac","lastSeen":7,"groups":["2222"]}]}"#,
        )])
        .await;
        let device = identity();
        let view = peers(&relay, &device).await.unwrap();
        assert_eq!(view.device_id, "me");
        assert_eq!(view.groups, vec!["2222".to_owned()]);
        assert_eq!(view.peers.len(), 1);
        assert_eq!(view.peers[0].device_id, "you");
        assert_eq!(view.peers[0].name.as_deref(), Some("Mac"));
        assert_eq!(view.peers[0].last_seen, Some(7));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn delivers_and_collects_wrapped_keys() {
        let (relay, recorded) = mock_relay(vec![
            ("/pair/key", 204, ""),
            (
                "/pair/keys",
                200,
                r#"{"deliveries":[{"groupId":"2222","wrappedKey":{"epk":"00","nonce":"01","ciphertext":"02"},"createdAt":5}]}"#,
            ),
        ])
        .await;
        let device = identity();
        let peer = identity();
        let wrapped = GroupKey::random().wrap_to(&peer.kex_pub()).unwrap();
        deliver_keys(
            &relay,
            &device,
            "2222",
            &[(peer.device_id().to_owned(), wrapped.clone())],
        )
        .await
        .unwrap();

        let collected = fetch_keys(&relay, &device).await.unwrap();
        assert_eq!(collected.len(), 1);
        assert_eq!(collected[0].group_id, "2222");
        assert_eq!(collected[0].wrapped_key.nonce, vec![0x01]);
        assert_eq!(collected[0].created_at, 5);

        let sent = crate::lock(&recorded);
        assert_eq!(sent.len(), 2);
        let body: serde_json::Value = serde_json::from_str(&sent[0].body).unwrap();
        assert_eq!(body["group_id"], "2222");
        assert_eq!(body["deliveries"][0]["device_id"], peer.device_id());
        assert_eq!(
            body["deliveries"][0]["wrapped_key"]["nonce"],
            hex_encode(&wrapped.nonce),
            "wrapped keys travel as hex"
        );
        let header = sent[0].authorization.clone().unwrap();
        let token = header.strip_prefix("Bearer ").unwrap();
        assert_eq!(
            verify_relay_jwt(token, &device.sign_pub(), RELAY_AUDIENCE, relay_now()).unwrap(),
            device.device_id()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn relay_errors_carry_their_status() {
        let (relay, _recorded) = mock_relay(vec![(
            "/pair/claim",
            409,
            r#"{"error":"pairing code already used"}"#,
        )])
        .await;
        let owner = identity();
        let joiner = identity();
        let code = owner.new_code(&hex_encode(&[6u8; ID_LEN]), relay_now()).unwrap();
        let error = claim(&relay, &code, &joiner, None, None).await.unwrap_err();
        assert!(matches!(error, PairingError::Relay { status: 409, .. }), "{error:?}");
    }

    // --- cross-language golden vector ------------------------------------

    /// The fixture the Node relay's tests read. Regenerate with
    /// `cargo test -p zeron-client --lib print_golden_vector -- --ignored --nocapture`.
    fn golden_device() -> DeviceIdentity {
        let sign = SigningKey::from_bytes(&[0x11u8; 32]);
        DeviceIdentity {
            device_id: hex_encode(&device_fingerprint(&sign.verifying_key().to_bytes())),
            sign,
            kex: StaticSecret::from([0x22u8; 32]),
        }
    }

    fn golden_code() -> PairingCode {
        let device = golden_device();
        let mut code = PairingCode {
            version: CODE_VERSION,
            group_id: [0x33u8; ID_LEN],
            device_id: device_fingerprint(&device.sign_pub()),
            sign_pub: device.sign_pub(),
            kex_pub: device.kex_pub(),
            expires_at: 1_700_000_600,
            nonce: std::array::from_fn(|i| i as u8),
            signature: [0u8; 64],
        };
        code.signature = device.sign(&code.signed_body());
        code
    }

    #[test]
    fn a_code_is_also_a_picture_to_scan() {
        let code = golden_code();
        let svg = code.qr_svg();
        // A document an app can draw: no prologue, one path of the modules.
        assert!(svg.starts_with("<svg"), "not an SVG document: {svg}");
        assert!(!svg.contains("<?xml"), "the prologue is not drawn");
        assert!(svg.contains("<path"), "the modules are a path");
        // The words are still there to copy and paste.
        assert!(code.encode().len() > 100, "a pairing code is long");
    }

    #[test]
    #[ignore = "prints the fixture relay/test/golden.test.ts and this module assert"]
    fn print_golden_vector() {
        let device = golden_device();
        let code = golden_code();
        let vector = serde_json::json!({
            "deviceId": device.device_id(),
            "signPub": hex_encode(&device.sign_pub()),
            "kexPub": hex_encode(&device.kex_pub()),
            "groupId": code.group_id_hex(),
            "expiresAt": code.expires_at,
            "code": code.encode(),
            "codeId": code.code_id(),
            "relayJwt": device.relay_jwt("relay", 1_700_000_000),
        });
        println!("{}", serde_json::to_string_pretty(&vector).unwrap());
    }

    fn golden_fixture() -> serde_json::Value {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../relay/fixtures/pairing-code.json");
        let bytes = std::fs::read(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        serde_json::from_slice(&bytes).expect("golden fixture is JSON")
    }

    #[test]
    fn golden_vector_matches_the_fixture() {
        let fixture = golden_fixture();
        let code = golden_code();

        assert_eq!(fixture["code"].as_str().unwrap(), code.encode());
        assert_eq!(fixture["codeId"].as_str().unwrap(), code.code_id());
        assert_eq!(fixture["deviceId"].as_str().unwrap(), code.device_id_hex());
        assert_eq!(fixture["groupId"].as_str().unwrap(), code.group_id_hex());
        assert_eq!(fixture["expiresAt"].as_i64().unwrap(), code.expires_at);

        // And it decodes back to itself.
        let decoded = PairingCode::decode(fixture["code"].as_str().unwrap()).unwrap();
        assert_eq!(decoded, code);
        assert_eq!(decoded.verify(1_700_000_000), Ok(()));

        // The JWT the relay must accept.
        let device = golden_device();
        let jwt = fixture["relayJwt"].as_str().unwrap();
        assert_eq!(
            verify_relay_jwt(jwt, &device.sign_pub(), "relay", 1_700_000_000).unwrap(),
            device.device_id()
        );
    }
}
