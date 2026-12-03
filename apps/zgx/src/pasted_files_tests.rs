//! Files pasted into the composer (a file manager's copy): the host copies
//! them into this app's own folder first, and the copies are what the draft
//! carries (`ui/ds/composer.luau`'s `on_paste_files`, src/pasted.rs). The
//! clipboard's files are the copying tool's own, and it takes them away with
//! its next copy, so a draft naming them went without its pictures, or not
//! at all.

use std::path::PathBuf;

use zgx::input::{InputEvent, Key, Modifiers, PointerButton};
use zgx_script::{testing::TestApp, ScriptHost};

const FIELD: &str = "role:textbox \"Message\"";

fn mount() -> TestApp {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui/chat_fixture.luau");
    let mut app = TestApp::with_desktop(|runtime| ScriptHost::new(runtime, path));
    app.ui.scene.borrow_mut().resize(900., 700.);
    app.frames(30);
    assert!(app.host.run_command("go_home"), "the fixture goes home");
    app.frames(30);
    app
}

/// A state's value as JSON: a script's own (`calls`) or a shared one
/// (`chat.composer.cargo`).
fn state(app: &TestApp, name: &str) -> String {
    let suffix = format!("::{name}");
    app.host
        .states()
        .into_iter()
        .find(|(n, _)| *n == name || n.ends_with(&suffix))
        .map(|(_, value)| value.to_json())
        .unwrap_or_default()
}

/// Clicks the composer's textbox, so it has the keys.
fn focus_composer(app: &mut TestApp) {
    let field = app.target(FIELD).expect("the composer's textbox");
    let b = app.ui.scene.borrow().hit_bounds(field);
    let (x, y) = (b.x + b.width / 2., b.y + b.height / 2.);
    let button = PointerButton::Primary;
    app.ui.dispatch(InputEvent::PointerDown { x, y, button });
    app.ui.dispatch(InputEvent::PointerUp { x, y, button });
    app.frames(5);
}

/// ⌘V (Ctrl+V elsewhere), as a window's Edit menu and keys do it.
fn paste(app: &mut TestApp) {
    let desktop = app.desktop.clone().expect("a desktop");
    let modifiers = Modifiers {
        meta: cfg!(target_os = "macos"),
        control: !cfg!(target_os = "macos"),
        ..Modifiers::default()
    };
    app.ui
        .clipboard_shortcut(&Key::Character("v".into()), modifiers, &*desktop);
    app.frames(10);
}

#[test]
fn pasted_files_are_copied_into_our_own_folder_and_carried_as_the_copies() {
    let mut app = mount();
    focus_composer(&mut app);
    // (The clipboard holds two files, as a file manager's copy leaves them.)
    app.desktop.as_ref().unwrap().copy_files(vec![
        PathBuf::from("/clipboard/shot.png"),
        PathBuf::from("/clipboard/notes.txt"),
    ]);
    paste(&mut app);
    assert_eq!(app.error(), None);
    // (The host was asked to copy them, and the draft carries the copies —
    // the clipboard's own are the copying tool's, and it takes them away.)
    let said = state(&app, "calls");
    assert!(said.contains("paste_files:shot.png,notes.txt"), "{said}");
    let cargo = state(&app, "chat.composer.cargo");
    assert!(cargo.contains("assets/pasted/shot.png"), "{cargo}");
    assert!(cargo.contains("assets/pasted/notes.txt"), "{cargo}");
    assert!(!cargo.contains("/clipboard/"), "not the clipboard's own: {cargo}");
}

#[test]
fn a_paste_with_no_files_in_it_is_left_to_the_text() {
    let mut app = mount();
    focus_composer(&mut app);
    app.desktop.as_ref().unwrap().copy("hello");
    paste(&mut app);
    assert_eq!(app.error(), None);
    // (Nothing asked of the host: words pasted, no chips.)
    assert!(!state(&app, "calls").contains("paste_files"));
    assert_eq!(state(&app, "chat.composer.text"), "\"hello\"");
}
