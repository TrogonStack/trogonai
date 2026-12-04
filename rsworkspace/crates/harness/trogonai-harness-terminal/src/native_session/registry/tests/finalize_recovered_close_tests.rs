use std::num::NonZeroU64;
use std::sync::Arc;

use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::env::NoEnvironment;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_listener::NoPrivateListeners;
use trogonai_harness_host::private_root::NoPrivateRoots;
use trogonai_harness_host::process::{Command, ProcessError, ProcessOutput, ProcessSpawn};
use trogonai_harness_host::trace::Tracer;

use crate::attention::AttentionState;
use crate::authority::AuthorityGeneration;
use crate::checkpoint::{ScreenRecovery, ScreenUnavailableReason};
use crate::cursor::RawCursor;
use crate::render::Dimensions;

use super::*;

fn a_record(backend: Backend, pid: Option<&str>, process_token: Option<&str>) -> Record {
    Record {
        session_id: session_id(),
        owner_session_id: session_id(),
        host_identity: "host".to_owned(),
        backend_identity: "0123456789abcdef0123456789abcdef".to_owned(),
        shell: "/bin/zsh".to_owned(),
        cwd: "/workspace".to_owned(),
        command: None,
        timeout_ms: None,
        timeout_at_ms: None,
        timed_out: false,
        backend,
        lifecycle: Lifecycle::Running,
        attention: AttentionState::idle(),
        dimensions: Dimensions::new(24, 80).expect("a size within bound"),
        pid: pid.map(str::to_owned),
        process_token: process_token.map(str::to_owned),
        takeover_owner_pid: None,
        takeover_owner_process_token: None,
        output_cursor: RawCursor::new(NonZeroU64::new(1).expect("nonzero"), 0),
        available_from: RawCursor::new(NonZeroU64::new(1).expect("nonzero"), 0),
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

/// A [`BackgroundProcesses`] whose `match_token` and `signal_process`
/// answers are fixed ahead of time, so a test states the host's
/// answer rather than a real process's. Every test below calls
/// [`finalize_recovered_native_close`] exactly once, so the scripted
/// answers need no interior mutability to be consumed only once.
struct ScriptedProcesses {
    match_result: TokenMatch,
    signal_result: Result<(), BackgroundProcessError>,
}

impl ScriptedProcesses {
    fn matching(match_result: TokenMatch) -> Self {
        Self {
            match_result,
            signal_result: Ok(()),
        }
    }

    fn signalling(signal_result: Result<(), BackgroundProcessError>) -> Self {
        Self {
            match_result: TokenMatch::Matched,
            signal_result,
        }
    }
}

impl BackgroundProcesses for ScriptedProcesses {
    fn match_token(&self, _pid: &str, _expected: &ProcessInstanceToken) -> TokenMatch {
        self.match_result
    }

    fn signal_process(&self, _pid: &str, _expected: &ProcessInstanceToken) -> Result<(), BackgroundProcessError> {
        self.signal_result.clone()
    }
}

fn a_token() -> &'static str {
    "linux:0123456789abcdef0123456789abcdef:9182734"
}

#[test]
fn a_record_with_no_pid_is_a_no_op() {
    let record = a_record(Backend::Native, None, Some(a_token()));
    let processes = ScriptedProcesses::matching(TokenMatch::Matched);

    assert_eq!(finalize_recovered_native_close(&processes, &record), Ok(()));
}

#[test]
fn a_record_with_no_process_token_is_a_no_op() {
    let record = a_record(Backend::Native, Some("123"), None);
    let processes = ScriptedProcesses::matching(TokenMatch::Matched);

    assert_eq!(finalize_recovered_native_close(&processes, &record), Ok(()));
}

#[test]
fn an_unparseable_token_cannot_confirm_the_process_identity() {
    let record = a_record(Backend::Native, Some("123"), Some("NOT LOWERCASE"));
    let processes = ScriptedProcesses::matching(TokenMatch::Matched);

    assert_eq!(
        finalize_recovered_native_close(&processes, &record),
        Err(FinalizeRecoveredNativeCloseError::ProcessIdentityUnavailable)
    );
}

#[test]
fn a_missing_process_is_a_no_op() {
    let record = a_record(Backend::Native, Some("123"), Some(a_token()));
    let processes = ScriptedProcesses::matching(TokenMatch::Missing);

    assert_eq!(finalize_recovered_native_close(&processes, &record), Ok(()));
}

#[test]
fn a_mismatched_process_is_a_no_op() {
    let record = a_record(Backend::Native, Some("123"), Some(a_token()));
    let processes = ScriptedProcesses::matching(TokenMatch::Mismatched);

    assert_eq!(finalize_recovered_native_close(&processes, &record), Ok(()));
}

#[test]
fn a_host_that_cannot_say_whether_the_process_matches_cannot_confirm_its_identity() {
    let record = a_record(Backend::Native, Some("123"), Some(a_token()));
    let processes = ScriptedProcesses::matching(TokenMatch::Unavailable);

    assert_eq!(
        finalize_recovered_native_close(&processes, &record),
        Err(FinalizeRecoveredNativeCloseError::ProcessIdentityUnavailable)
    );
}

#[test]
fn a_matched_process_is_signalled() {
    let record = a_record(Backend::Native, Some("123"), Some(a_token()));
    let processes = ScriptedProcesses::signalling(Ok(()));

    assert_eq!(finalize_recovered_native_close(&processes, &record), Ok(()));
}

#[test]
fn a_process_that_is_already_gone_by_the_time_it_is_signalled_is_a_no_op() {
    let record = a_record(Backend::Native, Some("123"), Some(a_token()));
    let processes = ScriptedProcesses::signalling(Err(BackgroundProcessError::ProcessNotFound));

    assert_eq!(finalize_recovered_native_close(&processes, &record), Ok(()));
}

#[test]
fn a_process_that_no_longer_matches_by_the_time_it_is_signalled_is_a_no_op() {
    let record = a_record(Backend::Native, Some("123"), Some(a_token()));
    let processes = ScriptedProcesses::signalling(Err(BackgroundProcessError::IdentityMismatch));

    assert_eq!(finalize_recovered_native_close(&processes, &record), Ok(()));
}

#[test]
fn a_host_that_cannot_say_whether_the_signal_landed_cannot_confirm_the_identity() {
    let record = a_record(Backend::Native, Some("123"), Some(a_token()));
    let processes = ScriptedProcesses::signalling(Err(BackgroundProcessError::IdentityIndeterminate));

    assert_eq!(
        finalize_recovered_native_close(&processes, &record),
        Err(FinalizeRecoveredNativeCloseError::ProcessIdentityUnavailable)
    );
}

#[test]
fn any_other_signalling_failure_propagates() {
    let record = a_record(Backend::Native, Some("123"), Some(a_token()));
    let processes = ScriptedProcesses::signalling(Err(BackgroundProcessError::Unsupported));

    assert_eq!(
        finalize_recovered_native_close(&processes, &record),
        Err(FinalizeRecoveredNativeCloseError::Process(
            BackgroundProcessError::Unsupported
        ))
    );
}

/// A [`ProcessSpawn`] that is never exercised: every
/// [`finalize_recovered_close_backend`] test below either takes the
/// native branch, which never reads this seam, or the tmux branch
/// with a backend identity `Paths::init` refuses before touching any
/// seam.
struct NeverSpawns;

#[async_trait::async_trait]
impl ProcessSpawn for NeverSpawns {
    async fn run(&self, _command: Command) -> Result<ProcessOutput, ProcessError> {
        unreachable!("no test exercises spawning a process")
    }
}

#[expect(clippy::too_many_arguments, reason = "one field per seam it composes")]
fn seams<'a>(
    background_processes: &'a dyn BackgroundProcesses,
    files: &'a trogonai_harness_host::memory::MemoryFileSystem,
    processes: &'a NeverSpawns,
    roots: &'a NoPrivateRoots,
    listeners: &'a NoPrivateListeners,
    clock: &'a FixedClock,
    timer: &'a FixedTimer,
    environment: &'a NoEnvironment,
    tracer: &'a Arc<Tracer>,
) -> NamespaceSeams<'a> {
    NamespaceSeams {
        files,
        processes,
        background_processes,
        roots,
        listeners,
        clock,
        timer,
        environment,
        tracer,
    }
}

#[test]
fn a_native_record_delegates_to_finalize_recovered_native_close() {
    let record = a_record(Backend::Native, None, None);
    let processes = ScriptedProcesses::matching(TokenMatch::Matched);
    let files = trogonai_harness_host::memory::MemoryFileSystem::new();
    let never_spawns = NeverSpawns;
    let roots = NoPrivateRoots;
    let listeners = NoPrivateListeners;
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let environment = NoEnvironment;
    let tracer = Arc::new(Tracer::disabled());
    let seams = seams(
        &processes,
        &files,
        &never_spawns,
        &roots,
        &listeners,
        &clock,
        &timer,
        &environment,
        &tracer,
    );

    let outcome = futures_executor::block_on(finalize_recovered_close_backend(
        &seams,
        "/durable",
        "/transport",
        &record,
    ));

    assert!(matches!(outcome, Ok(())));
}

#[test]
fn a_native_record_propagates_finalize_recovered_native_closes_error() {
    let record = a_record(Backend::Native, Some("123"), Some("NOT LOWERCASE"));
    let processes = ScriptedProcesses::matching(TokenMatch::Matched);
    let files = trogonai_harness_host::memory::MemoryFileSystem::new();
    let never_spawns = NeverSpawns;
    let roots = NoPrivateRoots;
    let listeners = NoPrivateListeners;
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let environment = NoEnvironment;
    let tracer = Arc::new(Tracer::disabled());
    let seams = seams(
        &processes,
        &files,
        &never_spawns,
        &roots,
        &listeners,
        &clock,
        &timer,
        &environment,
        &tracer,
    );

    let outcome = futures_executor::block_on(finalize_recovered_close_backend(
        &seams,
        "/durable",
        "/transport",
        &record,
    ));

    assert!(matches!(
        outcome,
        Err(FinalizeRecoveredCloseBackendError::Native(
            FinalizeRecoveredNativeCloseError::ProcessIdentityUnavailable
        ))
    ));
}

#[test]
fn a_tmux_record_with_an_invalid_backend_identity_is_refused_before_touching_any_seam() {
    let mut record = a_record(Backend::Tmux, None, None);
    record.backend_identity = "not-a-valid-identity".to_owned();
    let processes = UnavailableProcesses;
    let files = trogonai_harness_host::memory::MemoryFileSystem::new();
    let never_spawns = NeverSpawns;
    let roots = NoPrivateRoots;
    let listeners = NoPrivateListeners;
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let environment = NoEnvironment;
    let tracer = Arc::new(Tracer::disabled());
    let seams = seams(
        &processes,
        &files,
        &never_spawns,
        &roots,
        &listeners,
        &clock,
        &timer,
        &environment,
        &tracer,
    );

    let outcome = futures_executor::block_on(finalize_recovered_close_backend(
        &seams,
        "/durable",
        "/transport",
        &record,
    ));

    assert!(matches!(
        outcome,
        Err(FinalizeRecoveredCloseBackendError::Tmux(
            CleanupOwnedNamespaceCheckedError::Paths(_)
        ))
    ));
}
