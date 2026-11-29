use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::background_process::BackgroundProcessError;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_session::child_store::Mode;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::process_token::ProcessInstanceToken;

use crate::authority::AuthorityGeneration;
use crate::checkpoint::{ScreenRecovery, ScreenUnavailableReason};
use crate::cursor::RawCursor;
use crate::lifecycle::Lifecycle;
use crate::render::Dimensions;
use crate::shell::Backend;

use super::super::record_store::load_record;
use super::*;

struct Capturing(Result<ProcessInstanceToken, BackgroundProcessError>);

impl BackgroundProcesses for Capturing {
    fn capture_token(&self, _pid: &str) -> Result<ProcessInstanceToken, BackgroundProcessError> {
        self.0.clone()
    }
}

fn token(text: &str) -> ProcessInstanceToken {
    text.parse().expect("a well-formed token")
}

fn id(text: &str) -> SessionId {
    SessionId::new(text).expect("a well-formed session id")
}

fn cursor(segment: u64, offset: u64) -> RawCursor {
    RawCursor::new(segment.try_into().expect("nonzero"), offset)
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
        attention: AttentionState::new(crate::attention::Attention::UserTakeover, WriteLease::Human)
            .expect("a takeover holding the lease is a state"),
        dimensions: Dimensions::new(24, 80).expect("a size within bound"),
        pid: None,
        process_token: None,
        takeover_owner_pid: Some("7".to_owned()),
        takeover_owner_process_token: Some("linux:0123456789abcdef0123456789abcdef:7".to_owned()),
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

#[test]
fn a_record_without_the_human_write_lease_is_left_alone() {
    let mut capability = writable_capability();
    let mut record = a_record();
    record.attention = AttentionState::idle();
    record.takeover_owner_pid = None;
    record.takeover_owner_process_token = None;
    let before = record.clone();
    let processes = Capturing(Err(BackgroundProcessError::ProcessNotFound));

    let reconciled = block_on(reconcile_takeover_owner_record(
        &mut capability,
        &processes,
        &mut record,
        UnixMillis::new(1_000),
    ))
    .expect("nothing to save when there is nothing to reconcile");

    assert!(!reconciled);
    assert_eq!(before, record);
}

#[test]
fn a_takeover_owner_the_host_still_matches_is_left_alone() {
    let mut capability = writable_capability();
    let mut record = a_record();
    let before = record.clone();
    let processes = Capturing(Ok(token("linux:0123456789abcdef0123456789abcdef:7")));
    assert_eq!(
        record.takeover_owner_process_token.as_deref(),
        Some("linux:0123456789abcdef0123456789abcdef:7")
    );

    let reconciled = block_on(reconcile_takeover_owner_record(
        &mut capability,
        &processes,
        &mut record,
        UnixMillis::new(1_000),
    ))
    .expect("a live owner is not reconciled");

    assert!(!reconciled);
    assert_eq!(before, record);
}

#[test]
fn a_takeover_owner_the_host_cannot_be_asked_about_is_left_alone() {
    let mut capability = writable_capability();
    let mut record = a_record();
    let before = record.clone();
    let processes = Capturing(Err(BackgroundProcessError::Unsupported));

    let reconciled = block_on(reconcile_takeover_owner_record(
        &mut capability,
        &processes,
        &mut record,
        UnixMillis::new(1_000),
    ))
    .expect("evidence this host cannot offer is not reconciled");

    assert!(!reconciled);
    assert_eq!(before, record);
}

#[test]
fn an_orphaned_takeover_owner_is_cleared_and_saved() {
    let mut capability = writable_capability();
    let mut record = a_record();
    let processes = Capturing(Err(BackgroundProcessError::ProcessNotFound));

    let reconciled = block_on(reconcile_takeover_owner_record(
        &mut capability,
        &processes,
        &mut record,
        UnixMillis::new(5_000),
    ))
    .expect("an orphaned claim is reconciled");

    assert!(reconciled);
    assert_eq!(AttentionState::idle(), record.attention);
    assert_eq!(None, record.takeover_owner_pid);
    assert_eq!(None, record.takeover_owner_process_token);
    assert_eq!(5_000, record.updated_at_ms);

    let saved = block_on(load_record(&mut capability, &record.session_id)).expect("it was saved");
    assert_eq!(record, saved);
}

#[test]
fn a_mismatched_takeover_owner_is_cleared_and_saved() {
    let mut capability = writable_capability();
    let mut record = a_record();
    let processes = Capturing(Ok(token("linux:0123456789abcdef0123456789abcdef:9")));

    let reconciled = block_on(reconcile_takeover_owner_record(
        &mut capability,
        &processes,
        &mut record,
        UnixMillis::new(5_000),
    ))
    .expect("a mismatched claim is reconciled");

    assert!(reconciled);
    assert_eq!(AttentionState::idle(), record.attention);
}
