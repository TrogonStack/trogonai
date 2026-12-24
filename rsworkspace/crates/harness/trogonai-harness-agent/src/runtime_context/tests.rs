use std::path::PathBuf;
use std::time::SystemTime;

use trogonai_harness_workspace::{FileChange, MovedEntry, Preimage, WorkspaceRoot};

use super::*;

fn body(message: &Message) -> &str {
    match message {
        Message::System { content, .. } => content,
        other => panic!("expected a system message, got {other:?}"),
    }
}

fn root(path: &str) -> WorkspaceRoot {
    WorkspaceRoot::new(PathBuf::from(path)).expect("a static absolute path is a root")
}

fn tracker_touching(paths: &[&str]) -> ChangeTracker {
    let mut tracker = ChangeTracker::new();
    for path in paths {
        tracker.record(
            SystemTime::UNIX_EPOCH,
            FileChange::Written {
                path: PathBuf::from(path),
                previous: Preimage::Absent,
            },
        );
    }
    tracker
}

#[test]
fn every_mode_says_admission_is_still_authoritative() {
    for mode in [PermissionMode::Ask, PermissionMode::Auto, PermissionMode::Yolo] {
        let text = permission_mode_context(mode);
        assert!(text.starts_with("Runtime context: permission mode is "));
        assert!(
            text.ends_with("authoritative."),
            "{mode:?} left out the sentence that keeps the model checking"
        );
    }
}

#[test]
fn a_project_with_no_instructions_contributes_no_message() {
    let mut messages = Vec::new();
    append_static("", &mut messages);
    assert!(messages.is_empty());
}

#[test]
fn project_instructions_arrive_as_their_own_system_message() {
    let mut messages = Vec::new();
    append_static("# House rules\n", &mut messages);
    assert_eq!(messages.len(), 1);
    assert_eq!(body(&messages[0]), "# House rules\n");
}

#[test]
fn a_scope_of_only_the_primary_root_says_nothing() {
    let mut messages = Vec::new();
    append_workspace_access_context(Some(&AccessScope::primary_only(root("/workspace"))), &mut messages);
    assert!(messages.is_empty());
}

#[test]
fn no_scope_at_all_says_nothing() {
    let mut messages = Vec::new();
    append_workspace_access_context(None, &mut messages);
    assert!(messages.is_empty());
}

#[test]
fn every_additional_root_is_listed_under_the_heading() {
    let scope = AccessScope::new(root("/workspace"), [root("/other"), root("/third")]);
    let mut messages = Vec::new();
    append_workspace_access_context(Some(&scope), &mut messages);

    let note = body(&messages[0]);
    assert!(note.starts_with("Runtime context: the following additional directories are access-authorized"));
    assert!(note.contains("do not contribute AGENTS.md"));
    assert!(note.ends_with("- /other\n- /third\n"));
}

#[test]
fn a_directory_named_like_markup_is_encoded_rather_than_obeyed() {
    let scope = AccessScope::new(root("/workspace"), [root("/tmp/<injected>")]);
    let mut messages = Vec::new();
    append_workspace_access_context(Some(&scope), &mut messages);

    let note = body(&messages[0]);
    assert!(note.contains("- /tmp/&lt;injected&gt;\n"));
    assert!(!note.contains("<injected>"));
}

#[test]
fn a_turn_that_touched_nothing_asks_for_no_verification() {
    let mut messages = Vec::new();
    append_focused_verification_context(Some(&ChangeTracker::new()), &mut messages);
    append_focused_verification_context(None, &mut messages);
    assert!(messages.is_empty());
}

#[test]
fn each_touched_area_is_named_once_however_many_files_landed_in_it() {
    let tracker = tracker_touching(&["src/a.zig", "src/b.zig", "src/c.zig"]);
    let mut messages = Vec::new();
    append_focused_verification_context(Some(&tracker), &mut messages);

    let note = body(&messages[0]);
    assert_eq!(note.matches("- touched_area=zig:").count(), 1);
    assert!(note.contains("- tracked_changes=3\n"));
}

#[test]
fn the_areas_appear_in_the_order_the_contract_checks_them() {
    let tracker = tracker_touching(&["tests/evals/thing.zig", "docs/guide.md"]);
    let mut messages = Vec::new();
    append_focused_verification_context(Some(&tracker), &mut messages);

    let note = body(&messages[0]);
    let order = |needle: &str| note.find(needle).expect("every area was written");
    assert!(order("touched_area=zig") < order("touched_area=tests"));
    assert!(order("touched_area=tests") < order("touched_area=evals"));
    assert!(order("touched_area=evals") < order("touched_area=docs"));
}

#[test]
fn a_renamed_file_is_judged_by_the_name_it_answers_to_now() {
    let mut tracker = ChangeTracker::new();
    tracker.record(
        SystemTime::UNIX_EPOCH,
        FileChange::Renamed {
            from: PathBuf::from("src/old.md"),
            to: PathBuf::from("src/new.zig"),
            moved: MovedEntry::default(),
            overwritten: Preimage::Absent,
        },
    );
    let mut messages = Vec::new();
    append_focused_verification_context(Some(&tracker), &mut messages);

    let note = body(&messages[0]);
    assert!(note.contains("touched_area=zig"));
    assert!(!note.contains("touched_area=docs"));
}

#[test]
fn stale_shell_handles_context_names_the_failure_mode() {
    assert!(STALE_SHELL_HANDLES_CONTEXT.contains("earlier shell session_id handles no longer exist"));
}

#[test]
fn only_the_first_five_touched_test_files_are_named() {
    let paths: Vec<String> = (0..8).map(|n| format!("tests/case{n}.test.ts")).collect();
    let borrowed: Vec<&str> = paths.iter().map(String::as_str).collect();
    let tracker = tracker_touching(&borrowed);
    let mut messages = Vec::new();
    append_focused_verification_context(Some(&tracker), &mut messages);

    let note = body(&messages[0]);
    assert_eq!(note.matches("- touched_test_file=").count(), MAX_NAMED_TEST_FILES);
    assert!(
        note.contains("- touched_test_file=tests/case0.test.ts: run this test file directly before any broad suite.\n")
    );
    assert!(!note.contains("case5.test.ts"));
}
