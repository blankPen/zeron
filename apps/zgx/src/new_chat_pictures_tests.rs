//! Pictures added to a new chat go with its first message
//! (ui/tests/new_chat_pictures.test.luau): each of them rides along, and
//! nothing about them stops the send.

#[test]
fn new_chat_pictures_luau_suite_passes() {
    let ui = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui");
    let report = zgx_script::test_runner::run(&ui, Some("pictures"), |outcome| {
        if let Some(failure) = &outcome.failure {
            eprintln!("{}: {failure}", outcome.name);
        }
    })
    .expect("new chat pictures tests load");
    assert!(!report.outcomes.is_empty(), "no test matched");
    assert_eq!(report.failed(), 0, "{report:?}");
}
