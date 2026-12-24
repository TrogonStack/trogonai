use serde_json::json;

use super::*;

#[test]
fn each_kind_names_the_paths_its_arguments_carry() {
    let one = json!({ "path": "a.txt", "content": "x" });
    for kind in [
        FileChangeKind::Write,
        FileChangeKind::Edit,
        FileChangeKind::CreateDirectory,
        FileChangeKind::Remove,
    ] {
        assert_eq!(kind.paths(&one), Some(ChangedPaths::One("a.txt")), "{kind:?}");
    }
    let between = Some(ChangedPaths::Between {
        from: "a.txt",
        to: "b.txt",
    });
    assert_eq!(
        FileChangeKind::Rename.paths(&json!({ "old_path": "a.txt", "new_path": "b.txt" })),
        between
    );
    assert_eq!(
        FileChangeKind::Copy.paths(&json!({ "source": "a.txt", "destination": "b.txt" })),
        between
    );
}

#[test]
fn a_call_missing_a_path_names_none() {
    assert_eq!(FileChangeKind::Write.paths(&json!({ "path": 1 })), None);
    assert_eq!(FileChangeKind::Rename.paths(&json!({ "old_path": "a.txt" })), None);
}

#[test]
fn only_a_change_of_content_is_staged() {
    assert!(FileChangeKind::Write.stages_content() && FileChangeKind::Edit.stages_content());
    for kind in [
        FileChangeKind::CreateDirectory,
        FileChangeKind::Remove,
        FileChangeKind::Rename,
        FileChangeKind::Copy,
    ] {
        assert!(!kind.stages_content(), "{kind:?}");
    }
}
