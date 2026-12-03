//! The relay endpoint `zeron` resolves from its environment.
//!
//! The self-hosted relay (`relay/`) replaced the hosted Workers edge: the
//! deployment behind it is gone, so the default is the relay's own local
//! address and every deployment is configured explicitly.
//!
//!   ZERON_RELAY_URL   the relay's base URL (`http://127.0.0.1:27641`)
//!   ZERON_EDGE_URL    the old name for the same thing, still honoured
//!   <data>/relay-url  the same for a launch with no environment (a GUI)

/// The relay's default address: a relay started with `npm start` in `relay/`.
pub const DEFAULT_RELAY_URL: &str = "http://127.0.0.1:27641";

/// The file a desktop launch (no shell, no environment) points at its relay
/// with: `<data dir>/relay-url`, one URL, whitespace trimmed. The environment
/// wins over it.
pub const RELAY_FILE: &str = "relay-url";

/// The relay's base URL: `ZERON_RELAY_URL`, else the legacy `ZERON_EDGE_URL`,
/// else `<data dir>/relay-url`, else [`DEFAULT_RELAY_URL`].
pub fn relay_url_from_env() -> String {
    resolve(|key| std::env::var(key).ok(), relay_url_file(&crate::paths::data_dir()))
}

/// [`relay_url_from_env`] from its two sources (tests pass their own).
pub fn resolve(var: impl Fn(&str) -> Option<String>, file: Option<String>) -> String {
    configured(var).or(file).unwrap_or_else(|| DEFAULT_RELAY_URL.into())
}

/// The relay's base URL for a data dir: the environment, else that dir's
/// file, else `fallback`.
///
/// The desktop app's engine keeps the address in its own data dir (a
/// development build's engine has its own), so the file it reads is that
/// one — not the app's.
pub fn relay_url_for(data_dir: &std::path::Path, fallback: &str) -> String {
    configured(|key| std::env::var(key).ok())
        .or_else(|| relay_url_file(data_dir))
        .unwrap_or_else(|| fallback.to_owned())
}

/// The environment alone (the file is [`relay_url_file`]'s).
pub fn relay_url_from(var: impl Fn(&str) -> Option<String>) -> String {
    resolve(var, None)
}

fn configured(var: impl Fn(&str) -> Option<String>) -> Option<String> {
    let set = |key: &str| var(key).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    // `ZERON_ZGX_EDGE` is the desktop app's former name for the same thing.
    set("ZERON_RELAY_URL")
        .or_else(|| set("ZERON_ZGX_EDGE"))
        .or_else(|| set("ZERON_EDGE_URL"))
}

/// `<data dir>/relay-url`, when it names one.
pub fn relay_url_file(data_dir: &std::path::Path) -> Option<String> {
    let raw = std::fs::read_to_string(data_dir.join(RELAY_FILE)).ok()?;
    let url = raw.trim();
    (!url.is_empty()).then(|| url.trim_end_matches('/').to_owned())
}

/// The engine's IPC port: `ZERON_IPC_PORT`, else 27654.
pub fn ipc_port_from_env() -> u16 {
    ipc_port_from(std::env::var("ZERON_IPC_PORT").ok().as_deref())
}

/// [`ipc_port_from_env`] from the variable's value.
pub fn ipc_port_from(value: Option<&str>) -> u16 {
    value.and_then(|p| p.parse().ok()).unwrap_or(DEFAULT_IPC_PORT)
}

/// The production engine's IPC port.
pub const DEFAULT_IPC_PORT: u16 = 27654;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> =
            pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn without_an_override_the_relay_is_local() {
        assert_eq!(relay_url_from(env(&[])), DEFAULT_RELAY_URL);
        assert_eq!(DEFAULT_RELAY_URL, "http://127.0.0.1:27641");
    }

    #[test]
    fn the_relay_url_wins_over_the_legacy_name() {
        assert_eq!(
            relay_url_from(env(&[
                ("ZERON_RELAY_URL", "https://relay.example"),
                ("ZERON_EDGE_URL", "https://old.example"),
            ])),
            "https://relay.example"
        );
    }

    #[test]
    fn the_legacy_edge_url_is_still_honoured() {
        assert_eq!(
            relay_url_from(env(&[("ZERON_EDGE_URL", "https://old.example")])),
            "https://old.example"
        );
    }

    #[test]
    fn a_blank_override_is_no_override() {
        assert_eq!(
            relay_url_from(env(&[("ZERON_RELAY_URL", "  "), ("ZERON_EDGE_URL", "https://old.example")])),
            "https://old.example"
        );
        assert_eq!(relay_url_from(env(&[("ZERON_RELAY_URL", " "), ("ZERON_EDGE_URL", "")])), DEFAULT_RELAY_URL);
    }

    #[test]
    fn a_gui_launch_can_note_its_relay_in_the_data_dir() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(relay_url_file(dir.path()), None, "no file: nothing to read");
        std::fs::write(dir.path().join(RELAY_FILE), "  https://relay.example/ \n").unwrap();
        assert_eq!(relay_url_file(dir.path()).as_deref(), Some("https://relay.example"));
        std::fs::write(dir.path().join(RELAY_FILE), "   \n").unwrap();
        assert_eq!(relay_url_file(dir.path()), None, "blank: no relay named");
    }

    #[test]
    fn the_environment_wins_over_the_file() {
        let file = Some("https://from-file.example".to_owned());
        assert_eq!(
            resolve(env(&[("ZERON_RELAY_URL", "https://from-env.example")]), file.clone()),
            "https://from-env.example"
        );
        assert_eq!(resolve(env(&[]), file), "https://from-file.example");
        assert_eq!(resolve(env(&[]), None), DEFAULT_RELAY_URL);
    }
}
