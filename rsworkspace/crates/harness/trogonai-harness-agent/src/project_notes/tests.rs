use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;
use trogonai_harness_types::{ToolCallId, ToolName};

const ROOT: &str = "/w";

fn notes_in(files: &MemoryFileSystem) -> ProjectNotes {
    ProjectNotes::under(Arc::new(files.clone()), Path::new(ROOT))
}

/// A workspace with nothing in it yet.
fn workspace() -> MemoryFileSystem {
    MemoryFileSystem::new().with_directory(ROOT)
}

fn notes_path() -> PathBuf {
    Path::new(ROOT).join(NOTES_PATH)
}

#[test]
fn a_first_session_is_told_there_are_no_notes_yet() {
    assert!(opening_note(&Kept::Missing).contains("(none yet)"));
    assert!(opening_note(&Kept::Text("  \n".into())).contains("(none yet)"));
    assert!(opening_note(&Kept::Text("exit 3 on user errors".into())).contains("exit 3 on user errors"));
}

#[test]
fn notes_are_read_through_the_host() {
    let files = MemoryFileSystem::new().with_file(notes_path(), "exit 3 on user errors");
    assert_eq!(
        block_on(notes_in(&files).read()),
        Kept::Text("exit 3 on user errors".into())
    );
    assert_eq!(block_on(notes_in(&workspace()).read()), Kept::Missing);
}

#[test]
fn a_turn_that_wrote_files_but_not_the_notes_is_asked_once() {
    let files = workspace();
    let mut check = block_on(NotesCheck::start(notes_in(&files)));
    assert!(!block_on(check.asks()), "nothing written yet");
    block_on(check.stepped(true, false));
    assert!(block_on(check.asks()));
    assert!(!block_on(check.asks()), "only once");
}

#[test]
fn a_turn_that_updated_the_notes_is_not_asked() {
    let files = workspace().with_directory(Path::new(ROOT).join(".memory"));
    let mut check = block_on(NotesCheck::start(notes_in(&files)));
    block_on(check.stepped(true, false));
    block_on(files.write(&notes_path(), b"rules")).expect("the notes are written");
    assert!(!block_on(check.asks()));
}

#[test]
fn long_notes_are_cut_on_a_character_boundary() {
    let note = opening_note(&Kept::Text("é".repeat(NOTES_LIMIT_BYTES)));
    let shown = note.split_once(":\n").expect("the notes follow the heading").1;
    let kept = shown.split_once("\n[notes cut short]").expect("the cut is marked").0;
    assert!(kept.len() <= NOTES_LIMIT_BYTES);
    assert!(kept.chars().all(|c| c == 'é'));
}

#[test]
fn notes_not_there_yet_are_written_inside_the_workspace() {
    let files = workspace();

    assert!(block_on(notes_in(&files).write("use spaces\n")));
    assert_eq!(block_on(notes_in(&files).read()), Kept::Text("use spaces\n".into()));
}

#[test]
fn notes_linked_out_of_the_workspace_are_not_written() {
    let files = workspace()
        .with_file("/home/me/.bashrc", "mine")
        .with_link(notes_path(), "/home/me/.bashrc");

    assert!(!block_on(notes_in(&files).write("use spaces\n")));
    assert_eq!(
        block_on(files.read_to_string(Path::new("/home/me/.bashrc"))).expect("still there"),
        "mine"
    );
}

#[test]
fn notes_linked_out_of_the_workspace_are_neither_read_nor_asked_for() {
    let files = workspace()
        .with_file("/home/me/.aws/credentials", "secret")
        .with_link(notes_path(), "/home/me/.aws/credentials");
    let mut check = block_on(NotesCheck::start(notes_in(&files)));
    assert_eq!(block_on(notes_in(&files).read()), Kept::Refused);
    let note = check.opening_note();
    assert!(!note.contains("secret"), "{note}");
    assert!(note.contains("Do not write to it"), "{note}");
    block_on(check.stepped(true, false));
    assert!(!block_on(check.asks()));
}

#[test]
fn notes_linked_within_the_workspace_are_read() {
    let files = MemoryFileSystem::new()
        .with_file("/w/docs/notes.md", "exit 3 on user errors")
        .with_link(notes_path(), "/w/docs/notes.md");
    assert_eq!(
        block_on(notes_in(&files).read()),
        Kept::Text("exit 3 on user errors".into())
    );
}

#[test]
fn notes_too_large_to_be_notes_are_refused() {
    let huge = vec![b'a'; usize::try_from(NOTES_CEILING_BYTES).expect("fits") + 1];
    let files = MemoryFileSystem::new().with_bytes(notes_path(), huge);
    assert_eq!(block_on(notes_in(&files).read()), Kept::Refused);
}

#[test]
fn a_dangling_notes_link_is_refused_rather_than_written_through() {
    let files = workspace().with_link(notes_path(), "/home/me/.bashrc");
    assert_eq!(block_on(notes_in(&files).read()), Kept::Refused);
}

#[test]
fn a_dangling_notes_directory_link_is_refused() {
    let files = workspace().with_link("/w/.memory", "/home/me/elsewhere");
    assert_eq!(block_on(notes_in(&files).read()), Kept::Refused);
}

#[test]
fn notes_not_written_yet_under_a_directory_linked_inside_the_workspace_are_missing() {
    let files = MemoryFileSystem::new()
        .with_directory("/w/kept")
        .with_link("/w/.memory", "/w/kept");
    assert_eq!(block_on(notes_in(&files).read()), Kept::Missing);
}

#[test]
fn a_run_winding_down_is_told_to_save_its_notes_before_the_limit_cuts_it_off() {
    let note = super::winding_down("Time left in this run: about 14 minutes.".to_owned());
    assert!(note.starts_with("Time left in this run: about 14 minutes. "), "{note}");
    assert!(note.contains(&format!("Update {} now", super::NOTES_PATH)), "{note}");
    assert!(note.contains("cut off at its limit"), "{note}");
}

#[test]
fn only_notes_read_safely_may_be_asked_for_as_a_run_winds_down() {
    let kept = workspace().with_file(notes_path(), "exit 3 on user errors");
    assert!(block_on(NotesCheck::start(notes_in(&kept))).writable());
    assert!(block_on(NotesCheck::start(notes_in(&workspace()))).writable());
    let linked_out = workspace()
        .with_file("/home/me/.aws/credentials", "secret")
        .with_link(notes_path(), "/home/me/.aws/credentials");
    assert!(!block_on(NotesCheck::start(notes_in(&linked_out))).writable());
}

fn call_naming(path: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("edit-notes").expect("a call id"),
        ToolName::new("edit_file").expect("a tool name"),
        serde_json::json!({ "path": path }).to_string(),
    )
}

fn write_notes(files: &MemoryFileSystem, text: &str) {
    block_on(files.write(&notes_path(), text.as_bytes())).expect("the notes are written");
}

#[test]
fn notes_changed_elsewhere_after_the_turn_read_them_send_the_answer_back_with_the_change() {
    let files = workspace().with_file(notes_path(), "deploy region: eu-1\nowner: ana");
    let mut check = block_on(NotesCheck::start(notes_in(&files)));
    assert_eq!(block_on(check.changed_elsewhere()), None, "nothing changed yet");
    write_notes(&files, "deploy region: us-2\nowner: ana");
    let note = block_on(check.changed_elsewhere()).expect("the change is shown");
    assert!(note.contains("- deploy region: eu-1"), "{note}");
    assert!(note.contains("+ deploy region: us-2"), "{note}");
    assert!(!note.contains("owner"), "unchanged lines stay out: {note}");
    assert_eq!(block_on(check.changed_elsewhere()), None, "a change is shown once");
}

#[test]
fn a_new_entry_in_notes_the_turn_already_read_is_shown() {
    let files = workspace().with_file(notes_path(), "fleet price: 40");
    let mut check = block_on(NotesCheck::start(notes_in(&files)));
    write_notes(&files, "fleet price: 40\nfleet discount: 10%");
    let note = block_on(check.changed_elsewhere()).expect("the new entry is shown");
    assert!(note.contains("+ fleet discount: 10%"), "{note}");
}

#[test]
fn the_turns_own_edit_of_the_notes_is_not_shown_back_to_it() {
    let files = workspace().with_file(notes_path(), "deploy region: eu-1");
    let mut check = block_on(NotesCheck::start(notes_in(&files)));
    let seen_after = block_on(check.begin_step(&[call_naming(NOTES_PATH)]));
    write_notes(&files, "deploy region: eu-1\nexit 3 on user errors");
    block_on(check.stepped(true, seen_after));
    assert_eq!(block_on(check.changed_elsewhere()), None);
}

#[test]
fn a_step_that_did_not_name_the_notes_does_not_hide_a_change_made_elsewhere() {
    let files = workspace().with_file(notes_path(), "deploy region: eu-1");
    let mut check = block_on(NotesCheck::start(notes_in(&files)));
    write_notes(&files, "deploy region: us-2");
    let seen_after = block_on(check.begin_step(&[call_naming("src/main.rs")]));
    block_on(check.stepped(true, seen_after));
    assert!(block_on(check.changed_elsewhere()).is_some());
}

#[test]
fn notes_that_keep_changing_send_the_answer_back_a_few_times_at_most() {
    let files = workspace().with_file(notes_path(), "version 0");
    let mut check = block_on(NotesCheck::start(notes_in(&files)));
    for version in 1..=CHANGE_NOTES_PER_TURN {
        write_notes(&files, &format!("version {version}"));
        assert!(block_on(check.changed_elsewhere()).is_some(), "change {version}");
    }
    write_notes(&files, "version again");
    assert_eq!(block_on(check.changed_elsewhere()), None);
}

#[test]
fn notes_only_reordered_or_respaced_are_not_a_change() {
    let seen = Kept::Text("a\nb".into());
    assert_eq!(change_note(&seen, &Kept::Text("  b\n\na  ".into())), None);
    assert!(change_note(&Kept::Missing, &Kept::Text("first rule".into())).is_some());
}

#[test]
fn notes_that_could_not_be_read_safely_are_never_shown_as_changed() {
    let files = workspace()
        .with_file("/home/me/.aws/credentials", "secret")
        .with_link(notes_path(), "/home/me/.aws/credentials");
    let mut check = block_on(NotesCheck::start(notes_in(&files)));
    block_on(files.write(Path::new("/home/me/.aws/credentials"), b"rotated")).expect("written");
    assert_eq!(block_on(check.changed_elsewhere()), None);
}

#[test]
fn a_step_naming_the_notes_after_they_changed_elsewhere_does_not_hide_the_change() {
    let files = workspace().with_file(notes_path(), "deploy region: eu-1");
    let mut check = block_on(NotesCheck::start(notes_in(&files)));
    write_notes(&files, "deploy region: us-2");
    // A search that only quotes the path, or a read that failed, shows the
    // model nothing of the change.
    let seen_after = block_on(check.begin_step(&[call_naming(NOTES_PATH)]));
    block_on(check.stepped(false, seen_after));
    let note = block_on(check.changed_elsewhere()).expect("the change is still shown");
    assert!(note.contains("+ deploy region: us-2"), "{note}");
}
