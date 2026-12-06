use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;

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
    check.stepped(true);
    assert!(block_on(check.asks()));
    assert!(!block_on(check.asks()), "only once");
}

#[test]
fn a_turn_that_updated_the_notes_is_not_asked() {
    let files = workspace();
    let mut check = block_on(NotesCheck::start(notes_in(&files)));
    check.stepped(true);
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
fn notes_linked_out_of_the_workspace_are_neither_read_nor_asked_for() {
    let files = workspace()
        .with_file("/home/me/.aws/credentials", "secret")
        .with_link(notes_path(), "/home/me/.aws/credentials");
    let mut check = block_on(NotesCheck::start(notes_in(&files)));
    assert_eq!(block_on(notes_in(&files).read()), Kept::Refused);
    let note = check.opening_note();
    assert!(!note.contains("secret"), "{note}");
    assert!(note.contains("Do not write to it"), "{note}");
    check.stepped(true);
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
