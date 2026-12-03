//! Settings → Devices loads its pairing section (docs/plans/2026-12-02-device-pairing.md).
//!
//! The section is built even when hidden (an engine without pairing hides it,
//! and a pairing one opens it), so mounting the page exercises every node it
//! makes: the status row, the code line, the join field, the claim and peer
//! rows.

use std::path::PathBuf;

use zgx_script::{ScriptHost, Value, testing::TestApp};

fn ui_dir() -> PathBuf {
    std::env::var_os("ZERON_ZGX_TEST_UI")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui"))
}

/// Settings → Devices on its own (the shell fixture loads only Archived), with
/// a stub engine that answers nothing unless the test installs one.
fn devices() -> TestApp {
    let mut app = TestApp::new(|runtime| {
        let host = ScriptHost::new(runtime, ui_dir().join("devices_fixture.luau"));
        host.window_size(runtime.signal((1200., 900.)));
        host
    });
    app.ui.scene.borrow_mut().resize(1200., 900.);
    app.frames(30);
    assert_eq!(app.error(), None, "Devices failed to build");
    app
}

fn set(app: &mut TestApp, name: &str, json: &str) {
    app.host
        .set_state(name, Value::from_json(json).unwrap())
        .unwrap();
    app.frames(10);
}

/// Without a pairing answer (an engine that runs accounts) the page looks as
/// it did: no Pairing heading and no error surface.
#[test]
fn a_non_pairing_engine_shows_no_pairing_section() {
    let mut app = devices();
    let tree = app.tree();
    assert!(
        !tree.contains("Pairing\n") && !tree.contains("\"Pairing\""),
        "a non-pairing engine shows no pairing section:\n{tree}"
    );
    assert!(tree.contains("Devices"), "the page itself rendered");
}

/// A pairing status opens the section: this device's name, the code action and
/// the join field.
#[test]
fn a_pairing_status_opens_the_section() {
    let mut app = devices();
    set(
        &mut app,
        "settings_pairing",
        r#"{"deviceId":"ab12ab12ab12ab12ab12ab12ab12ab12","groupId":null,"paired":false,
            "name":"Test Mac","relayUrl":"http://127.0.0.1:27641"}"#,
    );
    set(&mut app, "settings_pairing_enabled", r#"true"#);
    assert_eq!(app.error(), None, "the pairing section failed to build");
    let tree = app.tree();
    assert!(tree.contains("This device"), "the status row rendered:\n{tree}");
    assert!(tree.contains("Show a pairing code"), "the code action rendered");
    assert!(tree.contains("Enter another device's code"), "the join action rendered");
}

/// A code being shown carries its countdown, and a claim waiting shows what is
/// waiting and when it lapses.
#[test]
fn a_code_and_a_waiting_claim_render() {
    let mut app = devices();
    set(
        &mut app,
        "settings_pairing",
        r#"{"deviceId":"ab12","groupId":"cd34","paired":true,"name":"Test Mac","relayUrl":"http://x"}"#,
    );
    set(&mut app, "settings_pairing_enabled", r#"true"#);
    set(
        &mut app,
        "settings_pairing_code",
        r#"{"code":"AAAAA-BBBBB-CCCCC","codeId":"ab12","groupId":"cd34","expiresAt":9999999999}"#,
    );
    assert!(app.tree().contains("AAAAA-BBBBB-CCCCC"), "the code line rendered");
    // A claim for this device to decide on.
    set(
        &mut app,
        "settings_pairing_pending",
        r#"[{"claimId":"c1","deviceId":"ef56ef56","name":"Test Phone","groupId":"cd34",
            "createdAt":1,"expiresAt":9999999999,"hasWrappedKey":false}]"#,
    );
    let tree = app.tree();
    assert!(tree.contains("Test Phone"), "the claim row rendered:\n{tree}");
    assert!(tree.contains("Approve") && tree.contains("Reject"), "the decision buttons rendered");
    // And a peer, with its revoke.
    set(
        &mut app,
        "settings_pairing_peers",
        r#"[{"deviceId":"ef56ef56","name":"Test Phone","lastSeen":1}]"#,
    );
    let tree = app.tree();
    assert!(tree.contains("Revoke"), "the peer row's revoke rendered:\n{tree}");
}
