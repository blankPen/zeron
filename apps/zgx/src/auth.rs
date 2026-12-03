//! Zeron's identity, for the scripts: the engine's session (src/engine) and
//! the calls setup makes as it (a username, and the onboarding pages
//! finished).
//!
//! **Device pairing is the identity** (`docs/plans/2026-12-02-device-pairing.md`):
//! the engine keeps this device's own key, and pairing joins a group; the
//! scripts show this device's code or enter another's (`account.pairing_*`).
//! A pairing device is signed in as itself from its first run; `paired` says
//! whether it is in a group, and setup waits for that.
//!
//! An engine that still runs accounts keeps the browser way in (legacy): it
//! builds the sign-in, catches the browser's return on its loopback, keeps
//! the session and refreshes it (`account.sign_in`/`account.cancel`).
//!
//! The engine owns all of it, so this app holds no session of its own. Here:
//!   - `account` follows the engine's `AuthStatus`;
//!   - a few calls the engine doesn't make carry the engine's bearer
//!     (`AccessToken`, local IPC only). They target the relay's address; the
//!     hosted edge that used to answer them is gone (`/auth/me`, usernames and
//!     onboarding already read as unavailable there).
//!
//! The relay is configurable: `ZERON_RELAY_URL` (`ZERON_ZGX_EDGE` and
//! `ZERON_EDGE_URL` still work as aliases), else `http://127.0.0.1:27641`.
//! Zeron.app's beta and a development build differ only in which engine they
//! start, not in which server they talk to.
//!
//! What scripts see, `account`:
//!   { state = "restoring" | "signed_out" | "waiting" | "signed_in",
//!     user = { id, email, first_name }?, failure = why the last sign-in
//!     didn't finish?, env = "staging" | "production" | "custom",
//!     pairing = this engine pairs devices instead of accounts,
//!     paired = it is in a group }
//! and call, each rejecting with an outcome word as its `message`:
//!   account.sign_in(kind)        the user; cancelled, timed_out
//!                                ("create" opens on a new account, asked
//!                                afresh; "existing" on signing in)
//!   account.cancel (an action)   gives up the sign-in waiting on the browser
//!   account.sign_out             nil
//!   account.username             your username, or nil
//!   account.check_username(name) { available, reason = invalid | reserved | taken }
//!   account.claim_username(name) { username }; taken, reserved, invalid,
//!                                already_claimed, not_ready, rate_limited
//!   account.onboarding           the onboarding pages finished: { id }
//!   account.onboarded({ id })    records them; every one finished
//! Any of them can also reject with offline, signed_out or failed.
//!
//! (A browser that turns the sign-in down ends at the engine's page; the
//! engine's session never arrives, so it ends `timed_out` or `cancelled`.
//! Earlier builds kept their own session in the Keychain, `sh.zeron.zgx`;
//! it is left as it is, unused.)

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value as Json, json};
use zgx_desktop::WindowContext;
use zgx_script::{ScriptHost, Shared, Value};

use crate::engine::{self, rpc::Watch};

/// Development builds' only: a beta build has none of it.
#[cfg(not(feature = "beta"))]
const STAGING: Env = Env {
    name: "staging",
    relay: zeron_cli::DEFAULT_RELAY_URL,
};
const PRODUCTION: Env = Env {
    name: "production",
    relay: zeron_cli::DEFAULT_RELAY_URL,
};

/// How long the browser has to come back (the engine forgets a sign-in
/// after 15 minutes).
const SIGN_IN_WAIT: Duration = Duration::from_secs(10 * 60);
/// How long a launch with no session kept waits for the engine's word before
/// saying signed out. (With one kept, it waits for the engine: [`gives_up_on_session`].)
const RESTORE_WAIT: Duration = Duration::from_secs(20);
/// A bearer this close to its end is asked for again.
const TOKEN_SLACK: i64 = 30;
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);

/// Why a call didn't give its answer: the word scripts get.
type Outcome = &'static str;

struct Env {
    name: &'static str,
    relay: &'static str,
}

/// Where the relay lives. The hosted Workers edge is gone: the app talks to
/// the self-hosted relay, whose address is configurable.
///
///   ZERON_RELAY_URL   the relay's base URL (http://127.0.0.1:27641)
///   ZERON_ZGX_EDGE    the variable this app used before the relay
pub struct Endpoint {
    pub name: &'static str,
    pub relay: String,
    /// Where the address came from: the launch's environment, the file
    /// Settings keeps, or the default.
    pub source: Source,
}

/// Where the relay's address came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// An environment variable named it.
    Env,
    /// The file in the engine's data dir named it.
    File,
    /// Nothing named it: the default address.
    Default,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Env => "env",
            Source::File => "file",
            Source::Default => "default",
        }
    }
}

/// The dir the relay's address is kept in: the engine's own data dir (a
/// development build's engine has its own, and so its own address).
///
/// Asked of the manager, not of the running engine: the engine's config is
/// built from this address, so asking the engine for its data dir here would
/// ask for itself.
pub fn relay_dir() -> std::path::PathBuf {
    crate::engine::manager::data_dir_now()
}

pub fn endpoint() -> Endpoint {
    endpoint_with(
        |key| std::env::var(key).ok().filter(|v: &String| !v.trim().is_empty()),
        zeron_cli::relay_url_file(&relay_dir()),
    )
}

/// The base address (staging's in a development build) and the relay's own:
/// `ZERON_RELAY_URL`, the app's former `ZERON_ZGX_EDGE`, or the legacy
/// `ZERON_EDGE_URL`, then `<data dir>/relay-url` (a launch from Finder has no
/// environment), else the base's.
fn endpoint_with(var: impl Fn(&str) -> Option<String>, file: Option<String>) -> Endpoint {
    let base = base_env(&var);
    let from_env = var("ZERON_RELAY_URL")
        .or_else(|| var("ZERON_ZGX_EDGE"))
        .or_else(|| var("ZERON_EDGE_URL"));
    let source = match (&from_env, &file) {
        (Some(_), _) => Source::Env,
        (None, Some(_)) => Source::File,
        (None, None) => Source::Default,
    };
    let relay = from_env.or(file);
    Endpoint {
        name: if relay.is_some() { "custom" } else { base.name },
        relay: relay.unwrap_or_else(|| base.relay.into()).trim_end_matches('/').into(),
        source,
    }
}

/// Keep the relay's address in the engine's data dir, where a launch from
/// Finder finds it: one URL, one line.
///
/// The address is checked before it is kept (see [`checked_relay`]).
pub fn set_relay(url: &str) -> Result<String, String> {
    write_relay_to(&relay_dir(), url)
}

/// The address as it would be kept: trimmed of its trailing slash, and
/// refused unless it is an http(s) URL with a host.
pub fn checked_relay(url: &str) -> Result<String, String> {
    let url = url.trim().trim_end_matches('/');
    let rest = match url.split_once("://") {
        Some(("http", rest)) | Some(("https", rest)) => rest,
        _ => return Err("invalid".into()),
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if host.is_empty() || host.contains(char::is_whitespace) {
        return Err("invalid".into());
    }
    Ok(url.to_owned())
}

/// Keep the relay's address in a dir: checked, then written.
fn write_relay_to(dir: &std::path::Path, url: &str) -> Result<String, String> {
    let url = checked_relay(url)?;
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    std::fs::write(dir.join(zeron_cli::RELAY_FILE), format!("{url}\n"))
        .map_err(|error| error.to_string())?;
    Ok(url)
}

/// What an address answers: whether a relay is there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// A relay answered its health check.
    Relay,
    /// Something answered, but not a relay's health check.
    NoRelay,
    /// Nothing answered.
    Offline,
}

impl Reach {
    pub fn as_str(self) -> &'static str {
        match self {
            Reach::Relay => "relay",
            Reach::NoRelay => "no_relay",
            Reach::Offline => "offline",
        }
    }
}

/// How long the health check waits: a relay on a slow link, not a dead one's
/// quarter of a minute.
const PROBE_TIMEOUT: Duration = Duration::from_secs(4);

/// Whether a relay is at `url`: its own `/health` (relay/src/index.ts)
/// answers `{"ok":true,"service":"zeron-relay"}`.
pub async fn probe(url: &str) -> Reach {
    let health = format!("{}/health", url.trim_end_matches('/'));
    let answer = off_thread(move || probe_get(&health)).await.unwrap_or(Http::Offline);
    reach_of(&answer)
}

/// What an answer to `/health` says about the address.
fn reach_of(answer: &Http) -> Reach {
    match answer {
        Http::Ok(json) if json["ok"] == Json::Bool(true) && json["service"] == Json::from("zeron-relay") => Reach::Relay,
        Http::Ok(_) | Http::Status(..) => Reach::NoRelay,
        Http::Offline => Reach::Offline,
    }
}

/// One health check, blocking: for a worker thread.
fn probe_get(url: &str) -> Http {
    let agent = ureq::AgentBuilder::new()
        .timeout(PROBE_TIMEOUT)
        .user_agent("zeron-zgx")
        .build();
    match agent.request("GET", url).set("accept", "application/json").call() {
        Ok(res) => Http::Ok(res.into_json().unwrap_or(Json::Null)),
        Err(ureq::Error::Status(status, res)) => Http::Status(status, res.into_json().unwrap_or(Json::Null)),
        Err(ureq::Error::Transport(_)) => Http::Offline,
    }
}

/// The build's base: development builds default to staging's identity,
/// beta builds to production's, and either may be named by `ZERON_ZGX_ENV`.
#[cfg(not(feature = "beta"))]
fn base_env(var: &impl Fn(&str) -> Option<String>) -> &'static Env {
    match var("ZERON_ZGX_ENV").as_deref() {
        Some("production" | "prod") => &PRODUCTION,
        _ => &STAGING,
    }
}

#[cfg(feature = "beta")]
fn base_env(_var: &impl Fn(&str) -> Option<String>) -> &'static Env {
    &PRODUCTION
}

/// Production's endpoint (the relay's default address).
pub fn production() -> Endpoint {
    Endpoint {
        name: PRODUCTION.name,
        relay: PRODUCTION.relay.into(),
        source: Source::Default,
    }
}

/// The relay the launch's environment names, if any: it wins over the file
/// Settings keeps, so the app and the engine both follow it.
fn env_relay() -> Option<String> {
    let var = |key: &str| std::env::var(key).ok().filter(|v: &String| !v.trim().is_empty());
    var("ZERON_RELAY_URL")
        .or_else(|| var("ZERON_ZGX_EDGE"))
        .or_else(|| var("ZERON_EDGE_URL"))
        .map(|v| v.trim().trim_end_matches('/').to_owned())
}

/// The address the app follows: the environment's, if it names one, else the
/// one Settings kept.
fn chosen_relay(env: Option<String>, url: &str) -> (String, Source) {
    match env {
        Some(relay) => (relay, Source::Env),
        None => (url.trim().trim_end_matches('/').to_owned(), Source::File),
    }
}

/// The relay's address as Settings changed it: this app's own calls follow
/// it from now on (the engine is started again with it).
pub fn use_relay(url: &str) {
    let (relay, source) = chosen_relay(env_relay(), url);
    AUTH.with(|a| {
        let mut endpoint = a.endpoint.borrow_mut();
        endpoint.relay = relay;
        endpoint.name = "custom";
        endpoint.source = source;
    });
}

#[cfg(test)]
mod endpoint_tests {
    use super::*;

    /// A variable set to the relay's own name for it.
    fn relay_vars(key: &str) -> Option<String> {
        match key {
            "ZERON_ZGX_ENV" => Some("staging".into()),
            "ZERON_RELAY_URL" => Some("https://relay.example".into()),
            _ => None,
        }
    }

    #[test]
    fn without_an_override_the_relay_is_the_default() {
        let at = endpoint_with(|_| None, None);
        assert_eq!(at.relay, zeron_cli::DEFAULT_RELAY_URL);
        assert_eq!(zeron_cli::DEFAULT_RELAY_URL, "http://127.0.0.1:27641");
    }

    #[test]
    fn a_configured_relay_is_custom_and_trimmed() {
        let at = endpoint_with(relay_vars, None);
        assert_eq!((at.name, at.relay.as_str()), ("custom", "https://relay.example"));
        let slashed = endpoint_with(|key| (key == "ZERON_RELAY_URL").then(|| "https://relay.example/".into()), None);
        assert_eq!(slashed.relay, "https://relay.example");
    }

    #[test]
    fn the_data_dir_file_serves_a_launch_from_finder() {
        let at = endpoint_with(|_| None, Some("https://relay.example".into()));
        assert_eq!((at.name, at.relay.as_str()), ("custom", "https://relay.example"));
        // The environment wins over the file.
        let at = endpoint_with(relay_vars, Some("https://from-file.example".into()));
        assert_eq!(at.relay, "https://relay.example");
    }

    #[test]
    fn a_health_check_says_whether_a_relay_answers() {
        assert_eq!(reach_of(&Http::Ok(json!({ "ok": true, "service": "zeron-relay" }))), Reach::Relay);
        // Something answers, but it isn't this relay.
        assert_eq!(reach_of(&Http::Ok(json!({ "ok": true, "service": "something-else" }))), Reach::NoRelay);
        assert_eq!(reach_of(&Http::Ok(json!({ "ok": false, "service": "zeron-relay" }))), Reach::NoRelay);
        assert_eq!(reach_of(&Http::Ok(Json::Null)), Reach::NoRelay);
        assert_eq!(reach_of(&Http::Status(404, Json::Null)), Reach::NoRelay);
        // Nothing answers.
        assert_eq!(reach_of(&Http::Offline), Reach::Offline);
    }

    #[test]
    fn the_environment_wins_over_the_kept_address() {
        assert_eq!(
            chosen_relay(Some("https://from-env.example".into()), "https://from-file.example"),
            ("https://from-env.example".into(), Source::Env)
        );
        assert_eq!(
            chosen_relay(None, "  https://from-file.example/  "),
            ("https://from-file.example".into(), Source::File)
        );
    }

    #[test]
    fn the_endpoint_says_where_the_address_came_from() {
        assert_eq!(endpoint_with(|_| None, None).source, Source::Default);
        assert_eq!(endpoint_with(|_| None, Some("https://relay.example".into())).source, Source::File);
        assert_eq!(endpoint_with(relay_vars, None).source, Source::Env);
        // The environment wins, and is said as such.
        assert_eq!(endpoint_with(relay_vars, Some("https://from-file.example".into())).source, Source::Env);
    }

    #[test]
    fn a_kept_address_is_checked_before_it_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(zeron_cli::RELAY_FILE);
        // A valid address: kept, trimmed of its trailing slash.
        let kept = write_relay_to(dir.path(), "  https://relay.example/  ").unwrap();
        assert_eq!(kept, "https://relay.example");
        assert_eq!(std::fs::read_to_string(&path).unwrap().trim(), "https://relay.example");
        // Anything that is not an http(s) URL with a host: refused.
        for bad in ["", "relay.example", "ftp://relay.example", "https://", "https:// two"] {
            assert!(write_relay_to(dir.path(), bad).is_err(), "{bad} should be refused");
        }
    }

    #[test]
    fn the_app_s_former_variable_and_the_legacy_one_still_work() {
        let former = endpoint_with(|key| (key == "ZERON_ZGX_EDGE").then(|| "https://relay.example".into()), None);
        assert_eq!(former.relay, "https://relay.example");
        let legacy = endpoint_with(|key| (key == "ZERON_EDGE_URL").then(|| "https://relay.example".into()), None);
        assert_eq!(legacy.relay, "https://relay.example");
        // The canonical one wins over both.
        let both = endpoint_with(
            |key| match key {
                "ZERON_RELAY_URL" => Some("https://new.example".into()),
                "ZERON_ZGX_EDGE" | "ZERON_EDGE_URL" => Some("https://old.example".into()),
                _ => None,
            },
            None,
        );
        assert_eq!(both.relay, "https://new.example");
    }

    #[cfg(not(feature = "beta"))]
    #[test]
    fn a_development_build_is_staging_unless_told() {
        assert_eq!(endpoint_with(|_| None, None).name, STAGING.name);
        let at = endpoint_with(|key| (key == "ZERON_ZGX_ENV").then(|| "production".into()), None);
        assert_eq!(at.name, PRODUCTION.name);
    }

    #[cfg(feature = "beta")]
    #[test]
    fn a_beta_build_is_production_unless_a_relay_is_named() {
        assert_eq!(endpoint_with(|_| None, None).name, PRODUCTION.name);
        assert_eq!(endpoint_with(relay_vars, None).name, "custom");
    }
}

#[derive(Clone, PartialEq)]
struct User {
    id: String,
    email: String,
    first_name: Option<String>,
}

/// The engine's session, as its `AuthStatus` says.
#[derive(Clone, PartialEq)]
enum Session {
    /// Not heard yet.
    Unknown,
    SignedOut,
    /// Signed in (its `org`, when the engine names one).
    SignedIn { user: User, org: Option<String> },
}

struct Access {
    token: String,
    expires: i64,
}

struct Auth {
    /// Where the relay is: changed by Settings, so the app's own calls
    /// follow the address the user kept.
    endpoint: RefCell<Endpoint>,
    accounts: RefCell<Vec<Shared>>,
    session: RefCell<Session>,
    /// A sign-in waiting on the browser.
    waiting: Cell<bool>,
    failure: Cell<Option<Outcome>>,
    /// The launch, with no session kept, gave up waiting for the engine:
    /// shown signed out.
    gave_up: Cell<bool>,
    access: RefCell<Option<Access>>,
    /// Moves on every sign-in, cancel and sign-out: what comes back for an
    /// older one changes nothing.
    generation: Cell<u64>,
    /// Signed out here, as asked: the next sign-in asks for an account
    /// afresh, not the one the browser is still signed into.
    signed_out_here: Cell<bool>,
    /// The engine's `AuthStatus`, on the current connection.
    watch: RefCell<Option<Watch>>,
    started: Cell<bool>,
    /// What waits for the account to be signed in (`set_up`).
    set_up_waiters: RefCell<Vec<zgx::task::LatestSender<()>>>,
}

/// What the engine answers a call that needs the workspace while the
/// account's setup isn't finished (the engine still finishing it): the
/// engine's deferred.rs `SETUP_INCOMPLETE`).
pub const SETUP_INCOMPLETE: &str = "setup_incomplete";

/// Whether an engine error is "the account's setup isn't finished".
pub fn setup_incomplete(error: &str) -> bool {
    error.contains(SETUP_INCOMPLETE)
}

/// Whether the account is signed in now: the engine answers workspace calls.
pub fn is_set_up() -> bool {
    AUTH.with(|a| matches!(&*a.session.borrow(), Session::SignedIn { .. }))
}

/// Once the account is signed in: at once if it is.
pub async fn set_up() {
    if is_set_up() {
        return;
    }
    let (tell, mut heard) = zgx::task::latest::<()>();
    AUTH.with(|a| a.set_up_waiters.borrow_mut().push(tell));
    heard.recv().await;
}

/// `call` (an engine call), again once the account is set up if it answered
/// `setup_incomplete`: what's asked while setup is still being finished
/// (the templates page, a consent window) arrives once it is.
pub async fn after_setup<T, F, Fut>(call: F) -> Result<T, String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    retry_after(call, set_up).await
}

/// How many times a call waits for setup before its answer is taken as is.
const SETUP_RETRIES: usize = 3;

async fn retry_after<T, F, Fut, W, WFut>(mut call: F, mut wait: W) -> Result<T, String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
    W: FnMut() -> WFut,
    WFut: std::future::Future<Output = ()>,
{
    for _ in 0..SETUP_RETRIES {
        match call().await {
            Err(error) if setup_incomplete(&error) => wait().await,
            other => return other,
        }
    }
    call().await
}

thread_local! {
    static AUTH: Rc<Auth> = Rc::new(Auth::new());
}

/// The account for `host`'s scripts: `account` and the `account.*` calls.
/// The first window to ask starts following the engine's session.
pub fn install(cx: &mut WindowContext, host: &ScriptHost) {
    engine::install(cx);
    let auth = AUTH.with(Rc::clone);
    auth.accounts
        .borrow_mut()
        .push(host.shared("account", auth.value()));
    if !auth.started.get() {
        auth.started.set(true);
        auth.clone().follow();
        cx.tasks.spawn(auth.clone().restore_deadline());
    }

    let a = auth.clone();
    host.async_action("account.sign_in", move |kind| {
        let a = a.clone();
        let create = text(&kind) == "create";
        { let allowed = crate::plugins::preview::refuse("account.sign_in"); async move { allowed?; a.sign_in(create).await.map_err(String::from) } }
    });
    let a = auth.clone();
    host.action("account.cancel", move |_| a.cancel());
    let a = auth.clone();
    host.async_action("account.sign_out", move |_| {
        let a = a.clone();
        { let allowed = crate::plugins::preview::refuse("account.sign_out"); async move { allowed?;
            a.sign_out().await;
            Ok(Value::Nil)
        } }
    });
    host.async_action("account.keeps_chats_local", move |_| async move {
        Ok(Value::Bool(engine::get().keeps_chats_local()))
    });
    host.async_action("account.keep_chats_local", move |on| { let allowed = crate::plugins::preview::refuse("account.keep_chats_local"); async move {
        allowed?;
        engine::get().keep_chats_local(matches!(on, Value::Bool(true)))?;
        Ok(Value::Nil)
    } });
    let a = auth.clone();
    host.async_action("account.username", move |_| {
        let a = a.clone();
        { let allowed = crate::plugins::preview::refuse("account.username"); async move { allowed?; a.username().await.map_err(String::from) } }
    });
    let a = auth.clone();
    host.async_action("account.check_username", move |name| {
        let a = a.clone();
        { let allowed = crate::plugins::preview::refuse("account.check_username"); async move { allowed?; a.check_username(text(&name)).await.map_err(String::from) } }
    });
    let a = auth.clone();
    host.async_action("account.claim_username", move |name| {
        let a = a.clone();
        { let allowed = crate::plugins::preview::refuse("account.claim_username"); async move { allowed?; a.claim_username(text(&name)).await.map_err(String::from) } }
    });
    let a = auth.clone();
    host.async_action("account.onboarding", move |_| {
        let a = a.clone();
        { let allowed = crate::plugins::preview::refuse("account.onboarding"); async move { allowed?; a.onboarding().await.map_err(String::from) } }
    });
    let a = auth.clone();
    host.async_action("account.onboarded", move |ids| {
        let a = a.clone();
        let ids: Vec<String> = match &ids {
            Value::List(list) => list.iter().map(text).collect(),
            _ => Vec::new(),
        };
        { let allowed = crate::plugins::preview::refuse("account.onboarded"); async move { allowed?; a.onboarded(ids).await.map_err(String::from) } }
    });
    // Pairing identity (`docs/plans/2026-12-02-device-pairing.md`): the way in
    // and the way back, in place of the browser. The engine owns every step;
    // the scripts show what it answers.
    let a = auth.clone();
    host.async_action("account.pairing_status", move |_| {
        let a = a.clone();
        { let allowed = crate::plugins::preview::refuse("account.pairing_status"); async move { allowed?; a.pairing("PairingStatus", json!({})).await.map_err(String::from) } }
    });
    let a = auth.clone();
    host.async_action("account.pairing_code", move |_| {
        let a = a.clone();
        { let allowed = crate::plugins::preview::refuse("account.pairing_code"); async move { allowed?; a.pairing("PairingCode", json!({})).await.map_err(String::from) } }
    });
    let a = auth.clone();
    host.async_action("account.pairing_claim", move |code| {
        let a = a.clone();
        let code = text(&code);
        { let allowed = crate::plugins::preview::refuse("account.pairing_claim"); async move { allowed?; a.pairing("PairingClaim", json!({ "code": code })).await.map_err(String::from) } }
    });
    let a = auth.clone();
    host.async_action("account.pairing_pending", move |_| {
        let a = a.clone();
        { let allowed = crate::plugins::preview::refuse("account.pairing_pending"); async move { allowed?; a.pairing("PairingPending", json!({})).await.map_err(String::from) } }
    });
    let a = auth.clone();
    host.async_action("account.pairing_approve", move |claim_id| {
        let a = a.clone();
        let claim_id = text(&claim_id);
        { let allowed = crate::plugins::preview::refuse("account.pairing_approve"); async move { allowed?; a.pairing("PairingApprove", json!({ "claimId": claim_id })).await.map_err(String::from) } }
    });
    let a = auth.clone();
    host.async_action("account.pairing_reject", move |claim_id| {
        let a = a.clone();
        let claim_id = text(&claim_id);
        { let allowed = crate::plugins::preview::refuse("account.pairing_reject"); async move { allowed?; a.pairing("PairingReject", json!({ "claimId": claim_id })).await.map_err(String::from) } }
    });
}

/// A call to the edge as the account, for the host's other calls (Settings'
/// profile, src/settings.rs): its status and body, or the
/// outcome word (offline, signed_out, failed).
/// Who is signed in, and the workspace the engine names for the session:
/// what a conversation link's workspace is hashed from.
pub(crate) fn signed_in() -> Option<(String, Option<String>)> {
    AUTH.with(|a| match &*a.session.borrow() {
        Session::SignedIn { user, org } => Some((user.id.clone(), org.clone())),
        _ => None,
    })
}

pub(crate) async fn edge(method: &'static str, path: String, body: Option<Json>) -> Result<(u16, Json), Outcome> {
    let auth = AUTH.with(Rc::clone);
    auth.authed(method, path, body).await
}

/// The same with a body of raw bytes (a photo), as `content_type`.
pub(crate) async fn edge_bytes(method: &'static str, path: String, bytes: Vec<u8>, content_type: &'static str) -> Result<(u16, Json), Outcome> {
    let auth = AUTH.with(Rc::clone);
    auth.authed_bytes(method, path, bytes, content_type).await
}

/// Whether the engine keeps a session, without reading it: a launch signed
/// in skips the intro.
pub fn session_exists() -> bool {
    let account = endpoint();
    engine::manager::Config::from_env(&account.relay)
        .is_ok_and(|config| config.data_dir.join("session.json").is_file())
}

/// Whether a launch still without the engine's answer shows signed out.
fn gives_up_on_session(session_kept: bool) -> bool {
    !session_kept
}

impl Auth {
    fn new() -> Self {
        let endpoint = endpoint();
        eprintln!(
            "zeron-zgx: account: {} (relay {}), kept by the engine",
            endpoint.name, endpoint.relay
        );
        Self {
            endpoint: RefCell::new(endpoint),
            accounts: RefCell::default(),
            session: RefCell::new(Session::Unknown),
            waiting: Cell::new(false),
            failure: Cell::new(None),
            gave_up: Cell::new(false),
            access: RefCell::default(),
            generation: Cell::new(0),
            signed_out_here: Cell::new(false),
            watch: RefCell::default(),
            started: Cell::new(false),
            set_up_waiters: RefCell::default(),
        }
    }

    fn value(&self) -> Value {
        let session = self.session.borrow();
        let state = match &*session {
            Session::SignedIn { .. } => "signed_in",
            _ if self.waiting.get() => "waiting",
            Session::Unknown if !self.gave_up.get() => "restoring",
            _ => "signed_out",
        };
        let paired = matches!(&*session, Session::SignedIn { org: Some(_), .. });
        let user = match &*session {
            Session::SignedIn { user, .. } => Value::record([
                ("id", Value::from(user.id.as_str())),
                ("email", Value::from(user.email.as_str())),
                ("first_name", user.first_name.as_deref().map_or(Value::Nil, Value::from)),
            ]),
            _ => Value::Nil,
        };
        Value::record([
            ("state", Value::from(state)),
            ("user", user),
            ("failure", self.failure.get().map_or(Value::Nil, Value::from)),
            ("env", Value::from(self.endpoint.borrow().name)),
            // Pairing identity (`docs/plans/2026-12-02-device-pairing.md`):
            // scripts show the pairing way in instead of the browser when the
            // engine runs one.
            ("pairing", Value::Bool(self.pairing_mode())),
            // In a group: the pairing step is done. A pairing device is
            // signed in as itself from its first run, so this is what tells
            // setup it may move on.
            ("paired", Value::Bool(paired)),
        ])
    }

    /// Whether this installation runs the engine in pairing mode: its device
    /// identity is in the data dir (`device.json`, mode 0600), which an engine
    /// on accounts never creates. Read from disk because the mode is the
    /// engine's, not this app's, and asking it over IPC costs a round trip
    /// before the engine may be up.
    fn pairing_mode(&self) -> bool {
        let relay = self.endpoint.borrow().relay.clone();
        engine::manager::Config::from_env(&relay)
        .is_ok_and(|config| config.data_dir.join("device.json").is_file())
    }

    fn publish(&self) {
        let value = self.value();
        for account in self.accounts.borrow().iter() {
            account.set(value.clone());
        }
    }

    fn signed_in(&self) -> bool {
        matches!(&*self.session.borrow(), Session::SignedIn { .. })
    }

    /// Follows the engine's session on every connection. A dropped
    /// connection changes nothing: the next one says where it stands.
    fn follow(self: Rc<Self>) {
        let weak = Rc::downgrade(&self);
        engine::get().on_connect(move |rpc| {
            let Some(auth) = weak.upgrade() else { return };
            let heard = Rc::downgrade(&auth);
            let watch = rpc.watch("AuthStatus", json!({}), move |item| {
                if let Some(auth) = heard.upgrade() {
                    let was_signed_in = auth.signed_in();
                    auth.heard(session_from(&item));
                    if auth.signed_in() && (!was_signed_in || auth.access.borrow().is_none()) {
                        let warm = auth.clone();
                        engine::get().spawn(async move {
                            let _ = warm.bearer().await;
                        });
                    }
                }
            });
            *auth.watch.borrow_mut() = Some(watch);
        });
    }

    fn heard(&self, session: Session) {
        let was_signed_in = self.signed_in();
        let changed = *self.session.borrow() != session;
        if changed {
            // A new session: its bearer is another.
            self.access.borrow_mut().take();
            crate::errors::set_bearer(None);
        }
        let now_signed_in = matches!(session, Session::SignedIn { .. });
        // A group is what the engine syncs through: a device that only has
        // its own identity (not yet paired) stays on the local workspace.
        let now_paired = matches!(session, Session::SignedIn { org: Some(_), .. });
        *self.session.borrow_mut() = session;
        // Signed in: what waited for it asks again (`after_setup`).
        if now_signed_in {
            for waiter in std::mem::take(&mut *self.set_up_waiters.borrow_mut()) {
                waiter.send(());
            }
        }
        if now_signed_in {
            self.failure.set(None);
        } else if was_signed_in && self.failure.get().is_none() && !self.signed_out_here.get() {
            // Signed out, not by asking here: the session was refused.
            eprintln!("zeron-zgx: account: the session ended");
            self.failure.set(Some("expired"));
        }
        engine::get().session(now_paired);
        if changed {
            crate::errors::record_breadcrumb("auth", if now_signed_in { "signed_in" } else { "signed_out" });
            self.publish();
        }
    }

    /// The launch's wait for the engine: with no session kept (or no engine
    /// this app could start to ask), none in time is signed out (the engine's
    /// word shows as soon as it answers). With one kept, only the engine can
    /// say it's gone, whatever keeps it from answering now.
    async fn restore_deadline(self: Rc<Self>) {
        zgx::timer::sleep(RESTORE_WAIT).await;
        let kept = session_exists() && engine::get().can_start();
        if *self.session.borrow() == Session::Unknown && gives_up_on_session(kept) {
            eprintln!("zeron-zgx: account: no answer from the engine yet; shown signed out");
            self.gave_up.set(true);
            self.publish();
        }
    }

    fn next_generation(&self) -> u64 {
        self.generation.set(self.generation.get() + 1);
        self.generation.get()
    }

    /// The engine's sign-in page, opened, then the engine's session awaited.
    async fn sign_in(self: Rc<Self>, create: bool) -> Result<Value, Outcome> {
        if self.signed_in() {
            return Ok(self.value());
        }
        let generation = self.next_generation();
        self.waiting.set(true);
        self.failure.set(None);
        self.publish();
        let result = self.browser_sign_in(create, generation).await;
        if self.generation.get() != generation {
            // Cancelled or signed out meanwhile: that already said so.
            return Err("cancelled");
        }
        self.waiting.set(false);
        match result {
            Ok(()) => {
                self.signed_out_here.set(false);
                self.publish();
                eprintln!("zeron-zgx: account: signed in");
                Ok(self.value())
            }
            Err(outcome) => {
                eprintln!("zeron-zgx: account: sign-in didn't finish ({outcome})");
                self.failure.set(Some(outcome));
                self.publish();
                Err(outcome)
            }
        }
    }

    /// `create` opens on making an account and asks for it afresh (a
    /// browser still signed into someone would otherwise hand back that
    /// account, unasked); signing in may reuse it, unless someone signed out
    /// here.
    async fn browser_sign_in(&self, create: bool, generation: u64) -> Result<(), Outcome> {
        let params = if create {
            json!({ "screenHint": "sign-up", "fresh": true })
        } else {
            json!({ "screenHint": "sign-in", "fresh": self.signed_out_here.get() })
        };
        let answer = engine::get()
            .call_soon("SignIn", params)
            .await
            .map_err(|error| {
                eprintln!("zeron-zgx: account: the engine didn't start a sign-in: {error}");
                engine::outcome(&error)
            })?;
        // Empty: the engine has no sign-in to do (development).
        if let Some(url) = answer["url"].as_str().filter(|url| !url.is_empty()) {
            if !url.starts_with("https://") {
                return Err("failed");
            }
            if let Err(error) = open_sign_in(url) {
                eprintln!("zeron-zgx: account: the browser didn't open: {error}");
                return Err("failed");
            }
        }
        let until = Instant::now() + SIGN_IN_WAIT;
        loop {
            if self.generation.get() != generation {
                return Err("cancelled");
            }
            if self.signed_in() {
                return Ok(());
            }
            if Instant::now() >= until {
                return Err("timed_out");
            }
            zgx::timer::sleep(Duration::from_millis(200)).await;
        }
    }

    fn cancel(&self) {
        if !self.waiting.get() {
            return;
        }
        self.next_generation();
        self.waiting.set(false);
        self.failure.set(Some("cancelled"));
        self.publish();
    }

    /// One of the engine's pairing calls (`docs/plans/2026-12-02-device-pairing.md`),
    /// as the scripts' `account.pairing_*` actions.
    async fn pairing(&self, method: &'static str, params: Json) -> Result<Value, Outcome> {
        match engine::get().call(method, params).await {
            Ok(reply) => Ok(Value::from_json(&reply.to_string()).unwrap_or(Value::Nil)),
            Err(error) => {
                eprintln!("zeron-zgx: account: {method} didn't answer: {error}");
                Err(engine::outcome(&error))
            }
        }
    }

    /// Signed out: the engine's session ended (the engine forgets it), as
    /// asked here.
    async fn sign_out(&self) {
        self.next_generation();
        self.waiting.set(false);
        self.signed_out_here.set(true);
        self.access.borrow_mut().take();
        crate::errors::set_bearer(None);
        if let Err(error) = engine::get().call("SignOut", json!({})).await {
            eprintln!("zeron-zgx: account: the engine didn't sign out: {error}");
        }
        *self.session.borrow_mut() = Session::SignedOut;
        self.failure.set(None);
        engine::get().session(false);
        self.publish();
        eprintln!("zeron-zgx: account: signed out");
    }

    /// The engine's bearer, kept until it nears its end.
    async fn bearer(&self) -> Result<String, Outcome> {
        if let Some(access) = &*self.access.borrow()
            && access.expires - now() > TOKEN_SLACK
        {
            return Ok(access.token.clone());
        }
        let answer = engine::get()
            .call("AccessToken", json!({}))
            .await
            .map_err(|error| engine::outcome(&error))?;
        let token = answer["token"].as_str().ok_or("failed")?.to_string();
        // No expiry said: used once, asked for again next time.
        let expires = answer["expiresAt"].as_i64().unwrap_or_else(now);
        crate::errors::set_bearer(Some(token.clone()));
        *self.access.borrow_mut() = Some(Access {
            token: token.clone(),
            expires,
        });
        Ok(token)
    }

    /// A call to the edge as the account: asked again once with a fresh
    /// bearer if the token was refused.
    async fn authed(
        &self,
        method: &'static str,
        path: String,
        body: Option<Json>,
    ) -> Result<(u16, Json), Outcome> {
        let url = format!("{}{path}", self.endpoint.borrow().relay);
        for attempt in 0..2 {
            let bearer = self.bearer().await?;
            let (url, body) = (url.clone(), body.clone());
            let answer = off_thread(move || request(method, &url, Some(&bearer), body))
                .await
                .unwrap_or(Http::Offline);
            match answer {
                Http::Ok(json) => return Ok((200, json)),
                Http::Status(401, _) if attempt == 0 => {
                    self.access.borrow_mut().take();
                }
                Http::Status(401, _) => return Err("signed_out"),
                Http::Status(status, json) => return Ok((status, json)),
                Http::Offline => return Err("offline"),
            }
        }
        Err("failed")
    }

    /// `authed`, with a body of raw bytes.
    async fn authed_bytes(
        &self,
        method: &'static str,
        path: String,
        bytes: Vec<u8>,
        content_type: &'static str,
    ) -> Result<(u16, Json), Outcome> {
        let url = format!("{}{path}", self.endpoint.borrow().relay);
        let bytes = std::sync::Arc::new(bytes);
        for attempt in 0..2 {
            let bearer = self.bearer().await?;
            let (url, bytes) = (url.clone(), bytes.clone());
            let answer = off_thread(move || request_bytes(method, &url, &bearer, &bytes, content_type))
                .await
                .unwrap_or(Http::Offline);
            match answer {
                Http::Ok(json) => return Ok((200, json)),
                Http::Status(401, _) if attempt == 0 => {
                    self.access.borrow_mut().take();
                }
                Http::Status(401, _) => return Err("signed_out"),
                Http::Status(status, json) => return Ok((status, json)),
                Http::Offline => return Err("offline"),
            }
        }
        Err("failed")
    }

    async fn username(&self) -> Result<Value, Outcome> {
        match self.authed("GET", "/username".into(), None).await? {
            (200, body) => Ok(body["username"].as_str().map_or(Value::Nil, Value::from)),
            _ => Err("failed"),
        }
    }

    /// The onboarding pages the account has finished (the edge's
    /// `GET /onboarding`): their ids, a list.
    async fn onboarding(&self) -> Result<Value, Outcome> {
        match self.authed("GET", "/onboarding".into(), None).await? {
            (200, body) => Ok(done_ids(&body)),
            _ => Err("failed"),
        }
    }

    /// Records onboarding pages `ids` as finished (`POST /onboarding`):
    /// every finished id, as GET answers.
    async fn onboarded(&self, ids: Vec<String>) -> Result<Value, Outcome> {
        let body = json!({ "done": ids });
        match self.authed("POST", "/onboarding".into(), Some(body)).await? {
            (200, body) => Ok(done_ids(&body)),
            (400, _) => Err("invalid"),
            _ => Err("failed"),
        }
    }

    async fn check_username(&self, name: String) -> Result<Value, Outcome> {
        let path = format!("/username/check?username={}", encode(&name));
        match self.authed("GET", path, None).await? {
            (200, body) => Ok(Value::record([
                ("available", Value::Bool(body["available"].as_bool() == Some(true))),
                ("reason", body["reason"].as_str().map_or(Value::Nil, Value::from)),
            ])),
            (429, _) => Err("rate_limited"),
            _ => Err("failed"),
        }
    }

    async fn claim_username(&self, name: String) -> Result<Value, Outcome> {
        let body = json!({ "username": name });
        match self.authed("POST", "/username".into(), Some(body)).await? {
            (200, body) => Ok(Value::record([(
                "username",
                body["username"].as_str().map_or(Value::Nil, Value::from),
            )])),
            (status, body) => Err(match (status, body["error"].as_str()) {
                (400, _) => "invalid",
                (403, Some("reserved_username")) => "reserved",
                (409, Some("username_taken")) => "taken",
                (409, Some("already_claimed")) => "already_claimed",
                (409, Some("not_ready")) => "not_ready",
                (429, _) => "rate_limited",
                _ => "failed",
            }),
        }
    }


}

/// The engine's `AuthStatus` (`{state, user?, orgId?}`) as a session. An
/// account the engine is still finishing setup for counts as signed in.
fn session_from(item: &Json) -> Session {
    let user = || {
        let u = &item["user"];
        Some(User {
            id: u["id"].as_str()?.into(),
            email: u["email"].as_str()?.into(),
            // The engine keeps the whole name; setup greets by the first.
            first_name: u["name"]
                .as_str()
                .and_then(|name| name.split_whitespace().next())
                .map(Into::into),
        })
    };
    match item["state"].as_str() {
        Some("signedIn") | Some("needsOrganization") => match user() {
            Some(user) => Session::SignedIn {
                user,
                org: item["orgId"].as_str().map(Into::into),
            },
            None => Session::SignedOut,
        },
        _ => Session::SignedOut,
    }
}

/// Opens a page the engine handed us in the browser. `ZERON_ZGX_PRIVATE_SIGNIN=1`
/// (development) opens it in a private Chrome window instead, so the
/// browser's own sessions (a Google account it signs into by itself) can't
/// pick the account: every sign-in asks.
pub fn open_sign_in(url: &str) -> std::io::Result<()> {
    if no_browser(url) {
        return Ok(());
    }
    if cfg!(target_os = "macos") && std::env::var_os("ZERON_ZGX_PRIVATE_SIGNIN").is_some() {
        return std::process::Command::new("/usr/bin/open")
            .args(["-na", "Google Chrome", "--args", "--incognito", url])
            .spawn()
            .map(|_| ());
    }
    open::that_detached(url)
}

/// `ZERON_ZGX_NO_BROWSER=1` (development: trying a flow without a browser
/// window opening on this Mac): the page isn't opened, only its host said.
/// Set to a file's path, the page goes in that file (owner-only), for a
/// test rig's own browser to open.
pub fn no_browser(url: &str) -> bool {
    let Some(setting) = crate::dev::smoke_switch("ZERON_ZGX_NO_BROWSER") else {
        return false;
    };
    let host = url.split("://").nth(1).and_then(|rest| rest.split(['/', '?']).next()).unwrap_or("");
    eprintln!("zeron-zgx: (not opened: a page on {host})");
    if setting != "1" {
        #[cfg(unix)]
        {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            let written = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&setting)
                .and_then(|mut file| file.write_all(url.as_bytes()));
            if let Err(error) = written {
                eprintln!("zeron-zgx: the page couldn't be written for the rig: {error}");
            }
        }
    }
    true
}

/// `{ done: { id: time } }`'s ids, as a list.
fn done_ids(body: &Json) -> Value {
    let ids: Vec<Value> = body["done"]
        .as_object()
        .map(|done| done.keys().map(|id| Value::from(id.as_str())).collect())
        .unwrap_or_default();
    Value::List(ids.into())
}

pub fn text(value: &Value) -> String {
    match value {
        Value::Str(s) => s.to_string(),
        _ => String::new(),
    }
}

// -- the edge ---------------------------------------------------------------

enum Http {
    Ok(Json),
    Status(u16, Json),
    Offline,
}

/// One request, blocking: for a worker thread.
fn request(method: &str, url: &str, bearer: Option<&str>, body: Option<Json>) -> Http {
    let agent = ureq::AgentBuilder::new()
        .timeout(HTTP_TIMEOUT)
        .user_agent("zeron-zgx")
        .build();
    let mut req = agent.request(method, url).set("accept", "application/json");
    if let Some(token) = bearer {
        req = req.set("authorization", &format!("Bearer {token}"));
    }
    let answer = match body {
        Some(body) => req.send_json(body),
        None => req.call(),
    };
    match answer {
        Ok(res) => Http::Ok(res.into_json().unwrap_or(Json::Null)),
        Err(ureq::Error::Status(status, res)) => Http::Status(status, res.into_json().unwrap_or(Json::Null)),
        Err(ureq::Error::Transport(_)) => Http::Offline,
    }
}

/// One request with a body of raw bytes, blocking: for a worker thread.
fn request_bytes(method: &str, url: &str, bearer: &str, bytes: &[u8], content_type: &str) -> Http {
    let agent = ureq::AgentBuilder::new()
        .timeout(HTTP_TIMEOUT)
        .user_agent("zeron-zgx")
        .build();
    let answer = agent
        .request(method, url)
        .set("accept", "application/json")
        .set("authorization", &format!("Bearer {bearer}"))
        .set("content-type", content_type)
        .send_bytes(bytes);
    match answer {
        Ok(res) => Http::Ok(res.into_json().unwrap_or(Json::Null)),
        Err(ureq::Error::Status(status, res)) => Http::Status(status, res.into_json().unwrap_or(Json::Null)),
        Err(ureq::Error::Transport(_)) => Http::Offline,
    }
}

/// `work` on a thread of its own, its answer awaited on the main thread
/// (None only if it panicked).
async fn off_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tx, mut rx) = zgx::task::latest();
    std::thread::spawn(move || {
        tx.send(work());
    });
    rx.recv().await
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A future run to its end on this thread (its waker unparks it).
    fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
        struct Unpark(std::thread::Thread);
        impl std::task::Wake for Unpark {
            fn wake(self: std::sync::Arc<Self>) {
                self.0.unpark();
            }
        }
        let waker = std::task::Waker::from(std::sync::Arc::new(Unpark(std::thread::current())));
        let mut cx = std::task::Context::from_waker(&waker);
        let mut future = std::pin::pin!(future);
        loop {
            if let std::task::Poll::Ready(v) = future.as_mut().poll(&mut cx) {
                return v;
            }
            std::thread::park_timeout(std::time::Duration::from_millis(50));
        }
    }

    /// A kept session is signed in until the engine says otherwise, however
    /// long it takes to answer; with none kept, sign-in is shown as before.
    #[test]
    fn a_kept_session_is_never_given_up_on() {
        assert!(!gives_up_on_session(true));
        assert!(gives_up_on_session(false));
    }

    /// While the account's setup isn't finished the engine answers template
    /// (and plugin) calls `setup_incomplete`: the call waits for setup, then
    /// asks again, and gets its answer; any other error is the answer.
    #[test]
    fn a_call_answered_setup_incomplete_asks_again_once_set_up() {
        let asked = Cell::new(0);
        let waited = Cell::new(0);
        let got = block_on(retry_after(
            || {
                asked.set(asked.get() + 1);
                let n = asked.get();
                async move { if n == 1 { Err::<&str, _>("capability: setup_incomplete".to_string()) } else { Ok("templates") } }
            },
            || {
                waited.set(waited.get() + 1);
                async {}
            },
        ));
        assert_eq!((got, asked.get(), waited.get()), (Ok("templates"), 2, 1));
        // Another error isn't retried.
        asked.set(0);
        let got = block_on(retry_after(
            || {
                asked.set(asked.get() + 1);
                async { Err::<(), _>("offline".to_string()) }
            },
            || async {},
        ));
        assert_eq!((got, asked.get()), (Err("offline".to_string()), 1));
        // Setup never finishing: given up on after a few, the error kept.
        asked.set(0);
        let got = block_on(retry_after(
            || {
                asked.set(asked.get() + 1);
                async { Err::<(), _>(SETUP_INCOMPLETE.to_string()) }
            },
            || async {},
        ));
        assert!(got.is_err_and(|e| setup_incomplete(&e)) && asked.get() == SETUP_RETRIES + 1);
    }

    /// `set_up` resolves once AuthStatus says someone is signed in.
    #[test]
    fn set_up_resolves_when_signed_in() {
        let auth = AUTH.with(Rc::clone);
        auth.heard(session_from(&json!({ "state": "signedOut" })));
        assert!(!is_set_up());
        let (tell, mut heard) = zgx::task::latest::<()>();
        auth.set_up_waiters.borrow_mut().push(tell);
        auth.heard(session_from(&json!({ "state": "signedIn", "user": { "id": "u", "email": "a@b.c" } })));
        assert!(is_set_up());
        assert_eq!(block_on(heard.recv()), Some(()));
        assert!(auth.set_up_waiters.borrow().is_empty());
        block_on(set_up());
    }

    #[test]
    fn the_engines_auth_status_reads_as_a_session() {
        assert!(matches!(session_from(&json!({ "state": "signedOut" })), Session::SignedOut));
        let user = json!({ "id": "u1", "email": "a@example.com", "name": "Ada Lovelace" });
        match session_from(&json!({ "state": "signedIn", "user": user, "orgId": "org_1" })) {
            Session::SignedIn { user, org } => {
                assert_eq!(user.first_name.as_deref(), Some("Ada"));
                assert_eq!(org.as_deref(), Some("org_1"));
            }
            _ => panic!("signed in"),
        }
        // The engine still finishing setup is signed in, with no workspace yet.
        assert!(matches!(
            session_from(&json!({ "state": "needsOrganization", "user": user })),
            Session::SignedIn { org: None, .. }
        ));
        // A user the engine didn't send can't be signed in.
        assert!(matches!(session_from(&json!({ "state": "signedIn" })), Session::SignedOut));
    }
}
