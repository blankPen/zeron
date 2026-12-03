//! Setup's first screen on a paired-device installation
//! (`docs/plans/2026-12-02-device-pairing.md`): the browser gives way to
//! pairing. An engine that runs accounts keeps the browser screen.
//!
//! The host's `account` says which identity the engine keeps (`pairing`),
//! and the engine answers `account.pairing_*`; the screen is read off the
//! scene, where the words are drawn.

use std::path::PathBuf;

use zgx_script::{ScriptHost, Value, testing::TestApp};

fn ui_dir() -> PathBuf {
    std::env::var_os("ZERON_ZGX_TEST_UI")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui"))
}

fn json(text: &str) -> Value {
    Value::from_json(text).unwrap()
}

/// Setup opened on sign-in with the engine's `account` as given, and the
/// engine answering pairing as this installation would.
fn setup_account(account: &'static str) -> TestApp {
    let mut app = TestApp::new(move |runtime| {
        let host = ScriptHost::new(runtime, ui_dir().join("app.luau"));
        host.shared("onboarding.start", "signin");
        host.shared("onboarding.arrived", true);
        host.shared("account", json(account));
        host.action("appearance", |_| {});
        host.async_action("account.pairing_status", |_| async {
            Ok(json(
                r#"{"deviceId":"ab12ab12ab12ab12ab12ab12ab12ab12","groupId":null,
                    "paired":false,"name":"Test Mac","relayUrl":"http://127.0.0.1:27641"}"#,
            ))
        });
        host.async_action("account.pairing_code", |_| async {
            Ok(json(
                r#"{"code":"AAAAA-BBBBB-CCCCC","codeId":"ab12",
                    "groupId":"cd34cd34cd34cd34","expiresAt":9999999999}"#,
            ))
        });
        host.async_action("account.pairing_pending", |_| async {
            Ok(json(
                r#"{"claims":[{"claimId":"c1","deviceId":"ef56ef56ef56ef56",
                    "name":"Test Phone","groupId":"cd34cd34cd34cd34","createdAt":1,
                    "expiresAt":9999999999,"hasWrappedKey":true}]}"#,
            ))
        });
        host.async_action("account.pairing_claim", |_| async { Ok(Value::Nil) });
        host.async_action("account.pairing_approve", |_| async { Ok(Value::Nil) });
        host.async_action("account.pairing_reject", |_| async { Ok(Value::Nil) });
        host
    });
    app.ui.scene.borrow_mut().resize(1205., 705.);
    app.frames(30);
    app
}

/// A pairing installation: signed in as itself, not yet in a group.
const PAIRING: &str = r#"{"state":"signed_in","user":{"id":"ab12ab12ab12ab12ab12ab12ab12ab12","email":""},"env":"none","pairing":true,"paired":false}"#;
/// A pairing installation that is in a group.
const PAIRED: &str = r#"{"state":"signed_in","user":{"id":"ab12ab12ab12ab12ab12ab12ab12ab12","email":""},"env":"none","pairing":true,"paired":true}"#;
/// An engine that runs accounts, signed out.
const ACCOUNT: &str = r#"{"state":"signed_out","env":"staging","pairing":false}"#;

fn setup(pairing: bool) -> TestApp {
    setup_account(if pairing { PAIRING } else { ACCOUNT })
}

/// An engine that runs accounts keeps the browser screen: the way in is the
/// browser, and no pairing words appear.
#[test]
fn an_account_engine_keeps_the_browser_screen() {
    let mut app = setup(false);
    assert_eq!(app.error(), None, "setup failed to load");
    let tree = app.tree();
    assert!(
        tree.contains("I already have an account"),
        "the browser screen rendered:\n{tree}"
    );
    assert!(
        !tree.contains("Pair this device"),
        "no pairing screen for an account engine:\n{tree}"
    );
}

/// A pairing installation opens on pairing: this device's code, or another
/// device's.
#[test]
fn a_pairing_engine_opens_on_pairing() {
    let mut app = setup(true);
    assert_eq!(app.error(), None, "setup failed to load");
    let tree = app.tree();
    assert!(
        tree.contains("Pair this device"),
        "the pairing screen rendered:\n{tree}"
    );
    assert!(tree.contains("Show a pairing code"), "the code action rendered");
    assert!(
        tree.contains("The other device's code"),
        "the join field rendered:\n{tree}"
    );
    assert!(
        !tree.contains("I already have an account"),
        "the browser's way in is gone:\n{tree}"
    );
}

/// In a group, setup moves past Sign in by itself (the device is signed in
/// as itself; the group is what the step waits for).
#[test]
fn a_paired_engine_moves_past_signin() {
    let mut app = setup_account(PAIRED);
    app.frames(60);
    assert_eq!(app.error(), None, "setup failed to load");
    let tree = app.tree();
    assert!(!tree.contains("Pair this device"), "pairing is done:\n{tree}");
    assert!(
        !tree.contains("I already have an account"),
        "no browser way in:\n{tree}"
    );
}

/// Showing a code draws it, and the claims it brings: another device
/// waiting on this one, with its decision.
#[test]
fn a_code_brings_the_claims_it_waits_on() {
    let mut app = setup(true);
    app.click(r#"role:button "Show a pairing code""#);
    app.frames(30);
    assert_eq!(app.error(), None, "showing a code failed");
    let tree = app.tree();
    assert!(tree.contains("AAAAA-BBBBB-CCCCC"), "the code rendered:\n{tree}");
    assert!(tree.contains("Test Phone"), "the claim rendered:\n{tree}");
    assert!(
        tree.contains("Approve") && tree.contains("Reject"),
        "the decision rendered:\n{tree}"
    );
}
