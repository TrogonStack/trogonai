use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::Mode;
use trogonai_harness_types::SessionId;

use crate::attention::AttentionState;
use crate::authority::AuthorityGeneration;
use crate::checkpoint::{ScreenRecovery, ScreenUnavailableReason};
use crate::cursor::RawCursor;
use crate::lifecycle::Lifecycle;
use crate::render::Dimensions;
use crate::shell::Backend;

use super::*;

fn id(text: &str) -> SessionId {
    SessionId::new(text).expect("a well-formed session id")
}

fn cursor(segment: u64, offset: u64) -> RawCursor {
    RawCursor::new(segment.try_into().expect("nonzero"), offset)
}

fn a_record() -> Record {
    Record {
        session_id: id("r-session"),
        owner_session_id: id("r-session"),
        host_identity: "host".to_owned(),
        backend_identity: "backend".to_owned(),
        shell: "/bin/zsh".to_owned(),
        cwd: "/workspace".to_owned(),
        command: None,
        timeout_ms: None,
        timeout_at_ms: None,
        timed_out: false,
        backend: Backend::Native,
        lifecycle: Lifecycle::Running,
        attention: AttentionState::idle(),
        dimensions: Dimensions::new(24, 80).expect("a size within bound"),
        pid: None,
        process_token: None,
        takeover_owner_pid: None,
        takeover_owner_process_token: None,
        output_cursor: cursor(1, 0),
        available_from: cursor(1, 0),
        raw_gap: None,
        raw_replay_exact: true,
        screen_recovery: ScreenRecovery::Unavailable(ScreenUnavailableReason::Missing),
        checkpoint_payload_bytes: 0,
        journal_payload_bytes: 0,
        journal_files: Vec::new(),
        journal_cleanup_through: 0,
        checkpoint_generation: 0,
        checkpoint_cleanup_generation: None,
        next_event_id: 1,
        acknowledged_event_id: 0,
        event_gap_through: 0,
        event_cleanup_through: 0,
        monitor_count: 0,
        authority_generation: AuthorityGeneration::first(),
        authority_revoked: false,
        termination: None,
        created_at_ms: 0,
        updated_at_ms: 0,
    }
}

fn writable_capability() -> SessionChildCapability {
    let root = MemoryPrivateDir::new();
    block_on(SessionChildCapability::init(
        Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
        "/home/p/.trogonai-agent/sessions/s1",
        Mode::Writable,
    ))
    .expect("a private directory is one trogonai will keep state in")
}

#[test]
fn a_saved_record_reads_back_the_same() {
    let mut capability = writable_capability();
    let record = a_record();

    block_on(save_record(&mut capability, &record)).expect("a well-formed record saves");
    let loaded = block_on(load_record(&mut capability, &record.session_id)).expect("it reads back");

    assert_eq!(loaded, record);
}

#[test]
fn saving_twice_replaces_rather_than_duplicates() {
    let mut capability = writable_capability();
    let mut record = a_record();

    block_on(save_record(&mut capability, &record)).expect("a well-formed record saves");
    record.updated_at_ms = 42;
    block_on(save_record(&mut capability, &record)).expect("a well-formed record saves");

    let loaded = block_on(load_record(&mut capability, &record.session_id)).expect("it reads back");
    assert_eq!(loaded.updated_at_ms, 42);
}

#[test]
fn an_invalid_record_is_never_written() {
    let mut capability = writable_capability();
    let mut record = a_record();
    record.cwd = "relative".to_owned();

    let error = block_on(save_record(&mut capability, &record))
        .expect_err("a record with a relative cwd fails its own validation");
    assert!(matches!(error, SaveRecordError::Invalid(_)));

    let not_found = block_on(load_record(&mut capability, &record.session_id))
        .expect_err("nothing was ever written for this session");
    assert!(matches!(not_found, LoadRecordError::NotFound));
}

#[test]
fn loading_a_session_that_was_never_saved_is_not_found() {
    let mut capability = writable_capability();

    let error = block_on(load_record(&mut capability, &id("nobody-here")))
        .expect_err("nothing was ever saved for this session");

    assert!(matches!(error, LoadRecordError::NotFound));
}
