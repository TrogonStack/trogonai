use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{FileKind, Mode, PrivateDirHandle, Stat};
use trogonai_harness_types::ModelId;
use trogonai_harness_types::config::{EffortName, ReasoningEffort};
use trogonai_harness_types::time::UnixMillis;

use crate::durable_state::{DurableSessionPreferences, DurableSessionState};
use crate::layout::WorkspaceRoot;

use super::*;

const READABLE_DIR: Mode = Mode::new(0o755);
const READABLE_FILE: Mode = Mode::new(0o644);

fn stat_of(kind: FileKind, links: u64, mode: Mode) -> Stat {
    Stat {
        kind,
        links,
        mode,
        size: 0,
        inode: 1,
        device: 1,
        modified_ns: 0,
        changed_ns: 0,
        owner: None,
    }
}

fn named(raw: &str) -> SessionId {
    SessionId::new(raw).expect("an identifier a directory may be called")
}

fn sessions_with(id: &str, mode: Mode) -> (Arc<MemoryPrivateDir>, Arc<MemoryPrivateDir>) {
    let sessions = MemoryPrivateDir::new();
    let session = sessions.put_dir(id, mode);
    (sessions, session)
}

fn opened(
    sessions: &Arc<MemoryPrivateDir>,
    id: &str,
    mode: OpenMode,
) -> Result<Arc<dyn PrivateDirHandle>, SessionOpenError> {
    block_on(open_session_dir(sessions.as_ref(), &named(id), mode))
}

fn refused(sessions: &Arc<MemoryPrivateDir>, id: &str, mode: OpenMode) -> Result<(), SessionOpenError> {
    opened(sessions, id, mode).map(|_| ())
}

fn reading(session: &Arc<MemoryPrivateDir>, name: &str, mode: OpenMode) -> Result<Vec<u8>, SessionOpenError> {
    let file = block_on(open_managed_file(session.as_ref(), name, mode))?;
    block_on(file.read_all(64)).map_err(SessionOpenError::Host)
}

fn making(session: &Arc<MemoryPrivateDir>, name: &str) -> Result<(), SessionOpenError> {
    block_on(create_managed_file(session.as_ref(), name)).map(|_| ())
}

fn state() -> DurableSessionState {
    DurableSessionState::new(
        named("s1"),
        WorkspaceRoot::new("/w").expect("an absolute workspace root"),
        UnixMillis::new(100),
        DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("r-model").expect("a model name"),
            effort: ReasoningEffort::Named(EffortName::new("medium").expect("an effort level")),
            fast_mode: true,
        },
    )
}

#[test]
fn a_session_directory_that_is_not_a_directory_is_not_one_to_open() {
    let stat = stat_of(FileKind::File, 1, Mode::PRIVATE_FILE);

    assert_eq!(
        verify_private_dir(stat, OpenMode::ReadOnly),
        Err(SessionOpenError::PathUnsafe)
    );
}

#[test]
fn a_session_directory_anyone_may_enter_still_reads() {
    let stat = stat_of(FileKind::Directory, 1, READABLE_DIR);

    assert_eq!(verify_private_dir(stat, OpenMode::ReadOnly), Ok(()));
}

#[test]
fn a_session_directory_a_writer_takes_has_to_be_its_owners_alone() {
    let stat = stat_of(FileKind::Directory, 1, READABLE_DIR);

    assert_eq!(
        verify_private_dir(stat, OpenMode::Writable),
        Err(SessionOpenError::PermissionsUnsupported)
    );
}

#[test]
fn a_file_beside_a_log_that_something_else_also_names_is_not_the_sessions() {
    let stat = stat_of(FileKind::File, 2, Mode::PRIVATE_FILE);

    assert_eq!(
        verify_managed_file(stat, OpenMode::ReadOnly),
        Err(SessionOpenError::PathUnsafe)
    );
}

#[test]
fn a_file_beside_a_log_anyone_may_read_still_reads() {
    let stat = stat_of(FileKind::File, 1, READABLE_FILE);

    assert_eq!(verify_managed_file(stat, OpenMode::ReadOnly), Ok(()));
}

#[test]
fn a_file_beside_a_log_a_writer_takes_has_to_be_its_owners_alone() {
    let stat = stat_of(FileKind::File, 1, READABLE_FILE);

    assert_eq!(
        verify_managed_file(stat, OpenMode::Writable),
        Err(SessionOpenError::PermissionsUnsupported)
    );
}

#[test]
fn the_directory_a_session_is_stored_in_is_the_one_its_name_leads_to() {
    let (sessions, session) = sessions_with("s1", Mode::PRIVATE_DIR);
    session.put_file(EVENTS_FILE, b"{}\n".to_vec(), Mode::PRIVATE_FILE);

    let dir = opened(&sessions, "s1", OpenMode::ReadOnly).expect("a session that is stored");

    assert_eq!(
        block_on(entry_exists(dir.as_ref(), EVENTS_FILE)),
        Ok(true),
        "the directory opened is the one the log was put in"
    );
}

#[test]
fn a_session_nothing_was_stored_under_has_no_directory_to_open() {
    let sessions = MemoryPrivateDir::new();

    assert_eq!(
        refused(&sessions, "s1", OpenMode::ReadOnly),
        Err(SessionOpenError::NotFound)
    );
}

#[test]
fn a_session_name_that_leads_somewhere_else_is_refused_rather_than_followed() {
    let sessions = MemoryPrivateDir::new();
    sessions.put_symlink("s1");

    assert_eq!(
        refused(&sessions, "s1", OpenMode::ReadOnly),
        Err(SessionOpenError::PathUnsafe)
    );
}

#[test]
fn a_session_name_that_leads_to_a_file_is_not_a_directory_to_open() {
    let sessions = MemoryPrivateDir::new();
    sessions.put_file("s1", b"not a session".to_vec(), Mode::PRIVATE_FILE);

    assert_eq!(
        refused(&sessions, "s1", OpenMode::ReadOnly),
        Err(SessionOpenError::PathUnsafe)
    );
}

#[test]
fn opening_a_session_to_write_puts_it_back_to_its_owners_alone() {
    let (sessions, session) = sessions_with("s1", READABLE_DIR);

    let dir = opened(&sessions, "s1", OpenMode::Writable).expect("a session trogonai may take over");

    assert_eq!(
        block_on(dir.stat()).expect("a directory that is there").mode,
        Mode::PRIVATE_DIR
    );
    assert_eq!(
        block_on(session.stat()).expect("the same directory").mode,
        Mode::PRIVATE_DIR
    );
}

#[test]
fn a_session_a_reader_opens_is_left_permitted_however_it_was_found() {
    let (sessions, session) = sessions_with("s1", READABLE_DIR);

    opened(&sessions, "s1", OpenMode::ReadOnly).expect("a session that is stored");

    assert_eq!(block_on(session.stat()).expect("the same directory").mode, READABLE_DIR);
}

#[test]
fn a_host_that_cannot_keep_a_session_to_its_owner_is_not_one_to_write_on() {
    let (sessions, _session) = sessions_with("s1", READABLE_DIR);
    sessions.faults().refuse_permissions();

    assert_eq!(
        refused(&sessions, "s1", OpenMode::Writable),
        Err(SessionOpenError::PermissionsUnsupported)
    );
}

#[test]
fn a_file_beside_a_log_is_opened_for_reading_however_it_is_permitted() {
    let session = MemoryPrivateDir::new();
    session.put_file(EVENTS_FILE, b"one".to_vec(), READABLE_FILE);

    assert_eq!(reading(&session, EVENTS_FILE, OpenMode::ReadOnly), Ok(b"one".to_vec()));
}

#[test]
fn a_file_beside_a_log_a_writer_opens_is_held_to_being_private() {
    let session = MemoryPrivateDir::new();
    session.put_file(EVENTS_FILE, b"one".to_vec(), READABLE_FILE);

    assert_eq!(
        reading(&session, EVENTS_FILE, OpenMode::Writable),
        Err(SessionOpenError::PermissionsUnsupported)
    );
}

#[test]
fn a_file_nothing_wrote_is_not_one_to_open() {
    let session = MemoryPrivateDir::new();

    assert_eq!(
        reading(&session, EVENTS_FILE, OpenMode::ReadOnly),
        Err(SessionOpenError::NotFound)
    );
}

#[test]
fn a_name_that_is_not_a_leaf_never_reaches_the_host_when_a_file_is_opened() {
    let session = MemoryPrivateDir::new();

    assert_eq!(
        reading(&session, "../events.jsonl", OpenMode::ReadOnly),
        Err(SessionOpenError::PathUnsafe)
    );
}

#[test]
fn a_new_file_beside_a_log_is_made_its_owners_alone() {
    let session = MemoryPrivateDir::new();

    making(&session, EVENTS_FILE).expect("a log trogonai may write");

    assert_eq!(session.read(EVENTS_FILE), Some(Vec::new()));
    assert_eq!(session.mode_of(EVENTS_FILE), Some(Mode::PRIVATE_FILE));
}

#[test]
fn a_file_already_written_is_never_written_over_by_making_one() {
    let session = MemoryPrivateDir::new();
    session.put_file(EVENTS_FILE, b"already here".to_vec(), Mode::PRIVATE_FILE);

    assert_eq!(making(&session, EVENTS_FILE), Err(SessionOpenError::AlreadyExists));
    assert_eq!(session.read(EVENTS_FILE), Some(b"already here".to_vec()));
}

#[test]
fn a_host_that_cannot_keep_a_new_file_private_leaves_no_log_trogonai_would_write_to() {
    let session = MemoryPrivateDir::new();
    session.faults().refuse_permissions();

    assert_eq!(
        making(&session, EVENTS_FILE),
        Err(SessionOpenError::PermissionsUnsupported)
    );
}

#[test]
fn every_refusal_from_opening_a_session_is_spelled_the_way_the_contract_spells_it() {
    assert_eq!(SessionOpenError::PathUnsafe.name(), "SessionPathUnsafe");
    assert_eq!(
        SessionOpenError::PermissionsUnsupported.name(),
        "PrivateStatePermissionsUnsupported"
    );
    assert_eq!(SessionOpenError::NotFound.name(), "FileNotFound");
    assert_eq!(SessionOpenError::AlreadyExists.name(), "PathAlreadyExists");
    assert_eq!(
        SessionOpenError::Host(HostFailureError::PermissionDenied).name(),
        "PermissionDenied"
    );
}

#[test]
fn two_sessions_written_down_the_same_way_are_the_same_session() {
    assert_eq!(durable_states_equal(&state(), &state()), Ok(true));
}

#[test]
fn two_sessions_that_differ_in_what_is_written_down_are_not_the_same() {
    let mut moved = state();
    moved.updated_at = UnixMillis::new(200);

    assert_eq!(durable_states_equal(&state(), &moved), Ok(false));
}
