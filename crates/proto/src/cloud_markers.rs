//! Cloud wire markers — the last of the Cloud sandbox, kept for the wire.
//!
//! The Cloud sandbox control plane (a hosted agent running in a remote
//! Linux sandbox) and the cloud credential vault were removed from the Rust
//! core. What is left here are the *markers* the edge still speaks: the
//! platform name, the device-id prefix and the registry capabilities a
//! device row may carry, plus the transcript markers a sandbox's setup
//! steps leave behind.
//!
//! Nothing in this crate mints a Cloud device any more, so these markers
//! only ever *recognise* one (a device row written by an older edge, or by
//! another client). Keep them: they are the wire's spelling of "this row
//! is a Cloud device", and dropping them would make every reader treat a
//! stale row as an ordinary device.

/// `Device::platform` of the logical Cloud device and of every session
/// device's engine.
pub const CLOUD_PLATFORM: &str = "cloud";

/// Device ids minted by the edge for Cloud devices (logical and session)
/// carry this prefix.
pub const CLOUD_DEVICE_PREFIX: &str = "cloud-";

/// Capability the logical Cloud device's registry row carried (earlier
/// builds listed it). It has no engine: never dial or forward to it.
pub const CLOUD_ACCOUNT_CAPABILITY: &str = "cloud-account";

/// Capability on a session device's row: an engine in one session's sandbox.
/// Device lists hide these; the logical Cloud device stands for them.
pub const CLOUD_SESSION_CAPABILITY: &str = "cloud-session";

/// Harnesses a Cloud device offered (wire `HarnessId` names): every built-in
/// agent. How each signs in there is [`crate::providers::cloud_credentials`].
/// Agents added from the ACP registry stay on the devices that added them.
pub const CLOUD_HARNESSES: &[&str] = &[
    "codex",
    "claude-code",
    "cursor",
    "devin",
    "grok",
    "hermes",
    "fx",
    "pi",
    "opencode",
    "antigravity",
    "muse",
];

/// A Cloud session machine's own setup steps — started or woke, cloned the
/// project, checked out the session branch — shown as tool chips that open
/// the first answer after it boots: `ToolCall::Unknown { name, input }` whose
/// input carries this key (`"start"`, `"wake"`, `"update"`, `"clone"`, `"branch"`).
pub const CLOUD_SETUP_KEY: &str = "cloudSetup";

/// The setup step a tool call records, if it is one ([`CLOUD_SETUP_KEY`]).
pub fn cloud_setup_step(call: &crate::ToolCall) -> Option<&str> {
    match call {
        crate::ToolCall::Unknown {
            input: Some(input), ..
        } => input.get(CLOUD_SETUP_KEY)?.as_str(),
        _ => None,
    }
}

const CLOUD_SETUP_ENTRY_SUFFIX: &str = ".cloud-setup";

/// The assistant entry holding the setup steps of the machine that
/// `message_id` brought up. The sender's placeholder chip ("Starting a Cloud
/// machine") uses the same entry id and [`cloud_setup_part_id`]`(.., "machine")`,
/// so the machine's own entry replaces it in place.
pub fn cloud_setup_entry_id(message_id: &str) -> String {
    format!("{message_id}{CLOUD_SETUP_ENTRY_SUFFIX}")
}

/// The message a [`cloud_setup_entry_id`] belongs to.
pub fn cloud_setup_message_id(entry_id: &str) -> Option<&str> {
    entry_id.strip_suffix(CLOUD_SETUP_ENTRY_SUFFIX)
}

/// One setup chip of that entry: `slot` is `machine` (start or wake),
/// `clone` or `branch`.
pub fn cloud_setup_part_id(message_id: &str, slot: &str) -> String {
    format!("{message_id}.cloud-{slot}")
}

/// The `targetDeviceId` the Providers page used for Cloud: account calls
/// (list, switch, forget, sign in) aimed at it were answered by that
/// device's engine from the vault. The vault is gone, so no engine answers
/// for it any more — the id is kept because clients still name it.
pub const CLOUD_ACCOUNTS_DEVICE: &str = "cloud";

/// Whether a device row is a Cloud device (the logical account's, or a
/// session machine's).
pub fn is_cloud_device(device_id: &str, platform: &str) -> bool {
    platform == CLOUD_PLATFORM || device_id.starts_with(CLOUD_DEVICE_PREFIX)
}
