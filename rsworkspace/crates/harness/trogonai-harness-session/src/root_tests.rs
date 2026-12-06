use futures_executor::block_on;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use super::*;

/// A home directory with nothing in it.
fn home() -> Arc<MemoryPrivateDir> {
    MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR)
}

/// The sessions directory under a home, made if a writer needs it.
fn open(home: &Arc<MemoryPrivateDir>, mode: OpenMode) -> Result<SessionsRoot, SessionOpenError> {
    block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", mode))
}

#[test]
fn a_writer_makes_the_two_directories_it_needs() {
    let home = home();
    let root = open(&home, OpenMode::Writable).expect("a writable root");

    assert!(root.sessions().is_some());
    assert_eq!(root.display_root(), Path::new("/home/ada/.trogonai-agent/sessions"));
    assert_eq!(home.names(), vec![Profile::DIR_NAME.to_owned()]);
}

#[test]
fn a_reader_finding_nothing_makes_nothing() {
    let home = home();
    let root = open(&home, OpenMode::ReadOnly).expect("an absent root");

    assert!(root.sessions().is_none());
    assert_eq!(root.display_root(), Path::new("/home/ada/.trogonai-agent/sessions"));
    assert!(home.names().is_empty(), "a read must not write");
}

#[test]
fn a_reader_finding_a_profile_but_no_sessions_makes_nothing() {
    let home = home();
    home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);

    let root = open(&home, OpenMode::ReadOnly).expect("an absent root");

    assert!(root.sessions().is_none());
}

#[test]
fn a_reader_finds_what_a_writer_left() {
    let home = home();
    open(&home, OpenMode::Writable).expect("a writable root");

    let root = open(&home, OpenMode::ReadOnly).expect("a read-only root");

    assert!(root.sessions().is_some());
}

#[test]
fn a_name_that_is_not_a_directory_is_refused_rather_than_replaced() {
    let home = home();
    home.put_file(Profile::DIR_NAME, b"not a directory".to_vec(), Mode::PRIVATE_FILE);

    assert_eq!(
        open(&home, OpenMode::ReadOnly).err(),
        Some(SessionOpenError::PathUnsafe)
    );
    assert_eq!(
        open(&home, OpenMode::Writable).err(),
        Some(SessionOpenError::PathUnsafe)
    );
}

#[test]
fn a_link_standing_in_for_the_profile_is_never_followed() {
    let home = home();
    home.put_symlink(Profile::DIR_NAME);

    assert_eq!(
        open(&home, OpenMode::ReadOnly).err(),
        Some(SessionOpenError::PathUnsafe)
    );
}

#[test]
fn a_reader_refuses_a_root_anybody_may_write_to() {
    let home = home();
    let durable = home.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);
    durable.put_dir(Profile::SESSIONS_DIR, Mode::new(0o777));

    assert_eq!(
        open(&home, OpenMode::ReadOnly).err(),
        Some(SessionOpenError::PermissionsUnsupported)
    );
}

#[test]
fn a_writer_that_cannot_hold_a_directory_to_itself_does_not_use_it() {
    let home = home();
    home.faults().refuse_permissions();

    assert_eq!(
        open(&home, OpenMode::Writable).err(),
        Some(SessionOpenError::PermissionsUnsupported)
    );
}

#[test]
fn an_absent_root_answers_every_question_the_same_way() {
    let root = SessionsRoot::absent("/home/ada/.trogonai-agent/sessions");

    assert_eq!(root.mode(), OpenMode::ReadOnly);
    assert_eq!(root.require().err(), Some(SessionOpenError::NotFound));
    assert_eq!(root.require_writable().err(), Some(SessionOpenError::NotFound));
}

#[test]
fn a_root_opened_to_be_read_is_never_written_through() {
    let home = home();
    open(&home, OpenMode::Writable).expect("a writable root");
    let root = open(&home, OpenMode::ReadOnly).expect("a read-only root");

    assert!(root.require().is_ok());
    assert_eq!(
        root.require_writable().err(),
        Some(SessionOpenError::NotFound),
        "a reader asking to write is asking for a store it never opened"
    );
}
