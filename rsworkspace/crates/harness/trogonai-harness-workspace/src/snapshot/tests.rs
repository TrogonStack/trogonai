use super::*;
use crate::commands::Action;
use crate::root::WorkspaceRoot;
use std::path::PathBuf;

fn directory(path: &str, saved: bool, command_line: bool, available: bool) -> AdditionalDirectory {
    AdditionalDirectory::from_parts(
        WorkspaceRoot::new(path).expect("an absolute directory"),
        saved,
        command_line,
        available,
    )
}

fn two_directories() -> Vec<AdditionalDirectory> {
    vec![
        directory("/tmp/shared", true, false, true),
        directory("/tmp/run-only", false, true, true),
    ]
}

fn snapshot(entries: &[AdditionalDirectory]) -> WorkspaceSnapshot<'_> {
    WorkspaceSnapshot {
        primary_directory: Path::new("/tmp/project"),
        saved_suppressed: false,
        additional_directories: entries,
        mutation: None,
    }
}

fn removal() -> Mutation {
    Mutation::new(Action::Remove(PathBuf::from("/tmp/removed")), false, true).with_launch_flag_can_restore(true)
}

#[test]
fn a_command_says_what_it_changed_and_warns_when_the_next_launch_would_undo_it() {
    let entries = two_directories();
    let mutation = removal();
    let text = snapshot(&entries).with_mutation(&mutation).render_text();

    assert!(text.contains(
        "[workspace] remove /tmp/removed saved_changed=false runtime_changed=true launch_flag_can_restore=true\n"
    ));
    assert!(text.contains(&format!("[workspace] {LAUNCH_FLAG_WARNING}\n")));
    assert!(text.contains(" - /tmp/run-only saved=false command_line=true available=true active=true\n"));
}

#[test]
fn the_document_says_the_same_thing_the_lines_do() {
    let entries = two_directories();
    let mutation = removal();

    assert_eq!(
        snapshot(&entries).with_mutation(&mutation).render(OutputFormat::Json),
        r#"{"kind":"workspace","action":"remove","changed":true,"primary_directory":"/tmp/project","saved_suppressed":false,"limit":16,"path":"/tmp/removed","saved_changed":false,"runtime_changed":true,"launch_flag_can_restore":true,"additional_directories":[{"path":"/tmp/shared","saved":true,"command_line":false,"available":true,"active":true},{"path":"/tmp/run-only","saved":false,"command_line":true,"available":true,"active":true}]}"#
    );
}

#[test]
fn a_removal_the_next_launch_cannot_undo_is_reported_without_the_warning() {
    let entries = two_directories();
    let mutation = Mutation::new(Action::Remove(PathBuf::from("/tmp/shared")), true, true);
    let snapshot = snapshot(&entries).with_mutation(&mutation);

    assert!(snapshot.render_text().contains("launch_flag_can_restore=false"));
    assert!(!snapshot.render_text().contains("repeating --add-dir"));
    assert!(snapshot.render_json().contains(r#""launch_flag_can_restore":false"#));
}

#[test]
fn a_listing_nobody_asked_to_change_is_still_a_listing() {
    let entries = two_directories();

    assert!(
        snapshot(&entries)
            .render_json()
            .contains(r#""action":"list","changed":false,"#)
    );
    assert!(!snapshot(&entries).render_json().contains("saved_changed"));
    assert!(!snapshot(&entries).render_text().contains("saved_changed"));
}

#[test]
fn clearing_every_directory_names_none_of_them() {
    let entries: Vec<AdditionalDirectory> = Vec::new();
    let mutation = Mutation::new(Action::Clear, true, true);
    let snapshot = snapshot(&entries).with_mutation(&mutation);

    assert!(
        snapshot
            .render_text()
            .contains("[workspace] clear saved_changed=true runtime_changed=true")
    );
    assert!(!snapshot.render_json().contains(r#""path""#));
}

#[test]
fn a_session_reaching_nothing_beyond_its_root_says_so_rather_than_trailing_off() {
    let entries: Vec<AdditionalDirectory> = Vec::new();

    assert_eq!(
        snapshot(&entries).render_text(),
        "[workspace] primary=/tmp/project\n\
         [workspace] saved_suppressed=false limit=16\n\
         [workspace] additional directories: (none)\n"
    );
    assert!(
        snapshot(&entries)
            .render_json()
            .ends_with(r#","additional_directories":[]}"#)
    );
}

#[test]
fn a_directory_that_is_configured_but_switched_off_is_still_listed() {
    let entries = vec![directory("/tmp/shared", true, false, true)];
    let suppressed = WorkspaceSnapshot {
        primary_directory: Path::new("/tmp/project"),
        saved_suppressed: true,
        additional_directories: &entries,
        mutation: None,
    };

    assert!(
        suppressed
            .render_text()
            .contains(" - /tmp/shared saved=true command_line=false available=true active=false\n"),
        "unplugging a drive must not read as trogonai having forgotten the directory"
    );
    assert!(suppressed.render_text().contains("saved_suppressed=true"));
}

#[test]
fn a_directory_nobody_can_see_right_now_keeps_its_place_in_the_list() {
    let entries = vec![directory("/tmp/gone", true, false, false)];

    assert!(
        snapshot(&entries)
            .render_text()
            .contains(" - /tmp/gone saved=true command_line=false available=false active=false\n")
    );
}

#[test]
fn a_directory_name_carrying_an_escape_cannot_reach_the_terminal_as_one() {
    let entries = vec![directory("/tmp/shared\u{1b}[31m\n", true, false, true)];
    let snapshot = WorkspaceSnapshot {
        primary_directory: Path::new("/tmp/project\r"),
        saved_suppressed: false,
        additional_directories: &entries,
        mutation: None,
    };
    let text = snapshot.render_text();

    assert!(text.contains("\\x1b[31m\\x0a"));
    assert!(text.contains("project\\x0d"));
    assert!(!text.contains('\u{1b}'));
    assert!(!text.contains('\r'));
}

#[test]
fn an_open_session_is_handed_the_facts_without_the_prefix_or_a_trailing_newline() {
    let entries = two_directories();
    let body = snapshot(&entries).render_interactive_body();

    assert!(body.starts_with("primary=/tmp/project\n"));
    assert!(!body.contains("[workspace]"));
    assert!(body.ends_with("active=true"));
}

#[test]
fn an_open_session_reaching_nothing_is_told_so_without_a_trailing_newline() {
    let entries: Vec<AdditionalDirectory> = Vec::new();

    assert!(
        snapshot(&entries)
            .render_interactive_body()
            .ends_with("additional directories: (none)")
    );
}

#[test]
fn a_snapshot_taken_from_a_scope_reports_what_the_scope_holds() {
    let access = WorkspaceAccess::empty(true);
    let snapshot = WorkspaceSnapshot::from_access(Path::new("/tmp/project"), &access);

    assert!(snapshot.render_text().contains("saved_suppressed=true"));
    assert!(snapshot.render_text().contains("additional directories: (none)"));
}
