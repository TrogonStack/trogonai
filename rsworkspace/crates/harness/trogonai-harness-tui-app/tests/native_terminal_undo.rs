//! Terminal `/undo` takes back a real agent edit and leaves later user edits alone.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::time::Duration;

use serde_json::json;

#[path = "../../trogonai-harness-cli/tests/support/pty_harness.rs"]
mod pty_harness_tests;
use pty_harness_tests as pty_harness;
#[path = "../../trogonai-harness-cli/tests/support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance::{Profile, Provider, Reply};
use terminal_acceptance_tests as terminal_acceptance;

const WATCHDOG: Duration = Duration::from_secs(60);

fn full_access(profile: &Profile) {
    profile.set_setting("permission_mode", json!("yolo"));
}

fn edit_note(id: &'static str, before: &'static str, after: &'static str) -> Reply {
    Reply::Tool {
        id,
        name: "edit_file",
        arguments: json!({"path":"note.txt", "old_string":before, "new_string":after}),
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn terminal_undo_restores_a_real_agent_edit_and_lists_itself_in_help() {
    const TEST: &str = "terminal_undo_restores_a_real_agent_edit_and_lists_itself_in_help";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = Provider::new(vec![
        edit_note("edit-note", "before", "after"),
        Reply::Text("UNDO_EDIT_DONE"),
    ]);
    let profile = Profile::new("terminal-undo-edit", Some(provider.url()), false);
    full_access(&profile);
    provider.retain_requests(&profile);
    let note = profile.workspace().join("note.txt");
    std::fs::write(&note, "before\n").expect("disposable workspace file");

    let terminal = pty_harness::AcceptancePty::start_with_watchdog(TEST, &profile, &["tui"], &[], WATCHDOG);
    terminal.submit("Edit the note.");
    terminal.until("UNDO_EDIT_DONE");
    assert_eq!(std::fs::read_to_string(&note).expect("the edited file"), "after\n");

    terminal.submit("/undo");
    terminal.until("restored note.txt");
    assert_eq!(
        std::fs::read_to_string(&note).expect("the restored file"),
        "before\n",
        "/undo must take the agent's edit back"
    );

    terminal.submit("/help");
    terminal.until("/undo");
    terminal.finish();
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn terminal_undo_leaves_a_later_user_edit_alone() {
    const TEST: &str = "terminal_undo_leaves_a_later_user_edit_alone";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = Provider::new(vec![
        edit_note("edit-note", "before", "after"),
        Reply::Text("UNDO_SAFE_DONE"),
    ]);
    let profile = Profile::new("terminal-undo-safeguard", Some(provider.url()), false);
    full_access(&profile);
    provider.retain_requests(&profile);
    let note = profile.workspace().join("note.txt");
    std::fs::write(&note, "before\n").expect("disposable workspace file");

    let terminal = pty_harness::AcceptancePty::start_with_watchdog(TEST, &profile, &["tui"], &[], WATCHDOG);
    terminal.submit("Edit the note.");
    terminal.until("UNDO_SAFE_DONE");
    assert_eq!(std::fs::read_to_string(&note).expect("the edited file"), "after\n");

    std::fs::write(&note, "user edit\n").expect("a later user edit");
    terminal.submit("/undo");
    terminal.until("changed since the change was made");
    assert_eq!(
        std::fs::read_to_string(&note).expect("the user's file"),
        "user edit\n",
        "/undo must not overwrite a later user edit"
    );

    terminal.submit("/undo");
    terminal.until("Nothing to undo");
    terminal.finish();
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:file-tool-components"
)]
fn terminal_undo_takes_back_renames_deletes_and_copies() {
    const TEST: &str = "terminal_undo_takes_back_renames_deletes_and_copies";
    if pty_harness::acceptance_child_or_skip(TEST) {
        return;
    }
    let provider = Provider::new(vec![
        Reply::Tool {
            id: "rename-note",
            name: "rename_file",
            arguments: json!({"old_path":"note.txt", "new_path":"moved.txt"}),
        },
        Reply::Text("RENAME_DONE"),
        Reply::Tool {
            id: "delete-note",
            name: "delete_file",
            arguments: json!({"path":"note.txt"}),
        },
        Reply::Text("DELETE_DONE"),
        Reply::Tool {
            id: "copy-note",
            name: "copy_file",
            arguments: json!({"source":"note.txt", "destination":"copy.txt"}),
        },
        Reply::Text("COPY_DONE"),
    ]);
    let profile = Profile::new("terminal-undo-entry-tools", Some(provider.url()), false);
    full_access(&profile);
    provider.retain_requests(&profile);
    let note = profile.workspace().join("note.txt");
    let moved = profile.workspace().join("moved.txt");
    let copied = profile.workspace().join("copy.txt");
    std::fs::write(&note, "before\n").expect("disposable workspace file");

    let terminal = pty_harness::AcceptancePty::start_with_watchdog(TEST, &profile, &["tui"], &[], WATCHDOG);
    terminal.submit("Rename the note.");
    terminal.until("RENAME_DONE");
    assert_eq!(std::fs::read_to_string(&moved).expect("the moved file"), "before\n");
    terminal.submit("/undo");
    terminal.until("note.txt -> moved.txt");
    assert_eq!(std::fs::read_to_string(&note).expect("the restored name"), "before\n");
    assert!(!moved.exists(), "the new name is gone again");

    terminal.submit("Delete the note.");
    terminal.until("DELETE_DONE");
    assert!(!note.exists(), "the note was deleted");
    terminal.submit("/undo");
    terminal.until("restored note.txt");
    assert_eq!(std::fs::read_to_string(&note).expect("the restored file"), "before\n");

    terminal.submit("Copy the note.");
    terminal.until("COPY_DONE");
    assert_eq!(std::fs::read_to_string(&copied).expect("the copied file"), "before\n");
    terminal.submit("/undo");
    terminal.until("removed copy.txt");
    assert!(!copied.exists(), "the copy is gone again");
    assert_eq!(
        std::fs::read_to_string(&note).expect("the source is untouched"),
        "before\n"
    );
    terminal.finish();
}
