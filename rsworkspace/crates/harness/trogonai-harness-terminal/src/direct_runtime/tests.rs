use std::num::NonZeroU64;

use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::{
    CancelToken, NoCurrentProcess, NoEnvironment, NoHostLauncher, NoPrivateListeners, NoPrivateRoots,
};

use super::*;
use crate::attention::AttentionState;
use crate::checkpoint::{ScreenRecovery, ScreenUnavailableReason};
use crate::client::ClientHost;
use crate::cursor::RawCursor;
use crate::frame::{decode_frame, encode_frame};
use crate::lifecycle::Lifecycle;
use crate::message::HostMessage;
use crate::protocol::{CURRENT_PROTOCOL_REVISION, ProtocolCapabilities};
use crate::result::{OutputPosition, ReturnOutcome, SessionFacts, StartResult};
use crate::shell::PersistenceLevel;

fn correlation(value: u64) -> CorrelationId {
    CorrelationId::new(NonZeroU64::new(value).expect("a nonzero exchange id"))
}

fn command(text: &str) -> CommandText {
    CommandText::new(text).expect("a valid command")
}

fn session(text: &str) -> SessionId {
    SessionId::new(text).expect("a valid session id")
}

#[test]
fn an_open_intent_is_first_wins_and_reports_occupied_without_mutation() {
    let mut runtime = Runtime::default();

    assert_eq!(
        runtime.request_open(session("terminal-a")),
        OpenIntentAdmission::Accepted
    );
    assert_eq!(runtime.pending_open_intent(), Some(&session("terminal-a")));
    assert_eq!(
        runtime.request_open(session("terminal-b")),
        OpenIntentAdmission::Occupied
    );
    assert_eq!(runtime.pending_open_intent(), Some(&session("terminal-a")));

    let taken = runtime.take_open_intent();
    assert_eq!(taken, Some(session("terminal-a")));
    assert_eq!(runtime.pending_open_intent(), None);

    assert_eq!(runtime.close(), DeinitDisposition::Settled);
}

#[test]
fn acknowledging_a_starting_notice_leaves_the_pending_entry_in_place() {
    let mut runtime = Runtime::default();
    runtime
        .pending
        .push(Pending::new(correlation(7), command("zig build test")));

    assert_eq!(runtime.pending_count(), 1);
    runtime.acknowledge_notice(correlation(7), NoticePhase::Starting);
    assert!(!runtime.pending[0].starting_pending);
    assert_eq!(runtime.pending_count(), 1);

    runtime.abandon("test_cleanup");
}

#[test]
fn acknowledging_a_final_notice_removes_the_pending_entry() {
    let mut runtime = Runtime::default();
    let mut pending = Pending::new(correlation(8), command("unresolved"));
    pending.starting_pending = false;
    pending.completion = Some(Completion {
        kind: crate::client::CompletionKind::Disconnected,
        correlation_id: Some(correlation(8)),
        incompatibility: None,
        missing_capabilities: crate::protocol::ProtocolCapabilities::default(),
        frame: None,
    });
    runtime.pending.push(pending);

    runtime.acknowledge_notice(correlation(8), NoticePhase::Final);
    assert_eq!(runtime.pending_count(), 0);
    assert!(!runtime.has_accepted_pending());
}

#[test]
fn abnormal_cleanup_releases_accepted_unresolved_outcomes() {
    let mut runtime = Runtime::default();
    let mut pending = Pending::new(correlation(8), command("unresolved"));
    pending.starting_pending = false;
    runtime.pending.push(pending);

    runtime.abandon("input_closed");
    assert!(!runtime.has_accepted_pending());
}

#[test]
fn settled_cleanup_distinguishes_empty_from_abnormal() {
    let mut settled = Runtime::default();
    assert_eq!(settled.close(), DeinitDisposition::Settled);

    let mut runtime = Runtime::default();
    runtime.pending.push(Pending::new(correlation(9), command("unsettled")));

    assert_eq!(runtime.close(), DeinitDisposition::Abnormal);
    assert!(!runtime.has_accepted_pending());
}

fn no_op_client_runtime() -> (CancelToken, FixedClock, FixedTimer) {
    let cancel = CancelToken::new();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    (cancel, clock, timer)
}

fn no_op_host<'host>(
    cancel: &'host CancelToken,
    clock: &'host FixedClock,
    timer: &'host FixedTimer,
) -> ClientHost<'host> {
    ClientHost {
        roots: &NoPrivateRoots,
        current_process: &NoCurrentProcess,
        environment: &NoEnvironment,
        listeners: &NoPrivateListeners,
        process_provider: &UnavailableProcesses,
        host_launcher: &NoHostLauncher,
        clock,
        timer,
        cancel,
    }
}

fn session_facts(session_id: &str) -> SessionFacts {
    SessionFacts {
        session_id: session(session_id),
        lifecycle: Lifecycle::Running,
        attention: AttentionState::idle(),
        backend: Backend::Native,
        persistence: PersistenceLevel::Durable,
        output: OutputPosition::new(
            RawCursor::new(NonZeroU64::new(1).expect("a segment past zero"), 0),
            None,
            None,
            ScreenRecovery::Unavailable(ScreenUnavailableReason::Missing),
        )
        .expect("a session that has written nothing"),
        model_managed: true,
        timed_out: false,
        next_actions: AllowedControls::READ
            .with(AllowedControls::SCREEN)
            .with(AllowedControls::INSPECT)
            .with(AllowedControls::LIST),
    }
}

fn start_response_frame(correlation_id: CorrelationId, session_id: &str) -> HostMessage {
    let outcome = ActionOutcome::Success(ActionResult::Start(Box::new(StartResult {
        session: session_facts(session_id),
        outcome: ReturnOutcome::Started,
    })));
    let encoded = encode_frame(
        CURRENT_PROTOCOL_REVISION,
        ProtocolCapabilities::from_bits(0),
        Some(correlation_id),
        &MessagePayload::Response(Box::new(outcome)),
    )
    .expect("a response frame encodes");
    decode_frame(&encoded).expect("and reads back")
}

#[test]
fn direct_lifecycle_retains_indeterminate_completion_without_fabricating_failure() {
    let (cancel, clock, timer) = no_op_client_runtime();
    let host = no_op_host(&cancel, &clock, &timer);
    let mut terminal_client = crate::client::Runtime::new(&host);

    let mut runtime = Runtime::default();
    runtime
        .pending
        .push(Pending::new(correlation(7), command("zig build test")));

    let first_start = runtime
        .next_notice(&mut terminal_client)
        .expect("the admitted start reports as starting");
    assert_eq!(first_start.phase(), NoticePhase::Starting);
    assert_eq!(
        runtime
            .next_notice(&mut terminal_client)
            .expect("still starting until acknowledged")
            .phase(),
        NoticePhase::Starting
    );
    runtime.acknowledge_notice(first_start.correlation_id(), first_start.phase());
    assert!(runtime.next_notice(&mut terminal_client).is_none());

    runtime.pending[0].completion = Some(Completion {
        kind: CompletionKind::Disconnected,
        correlation_id: Some(correlation(7)),
        incompatibility: None,
        missing_capabilities: crate::protocol::ProtocolCapabilities::default(),
        frame: None,
    });
    assert!(runtime.next_notice(&mut terminal_client).is_none());
    assert!(runtime.has_accepted_pending());
    assert_eq!(
        runtime.pending[0]
            .completion
            .as_ref()
            .expect("a completion was set")
            .kind,
        CompletionKind::Disconnected
    );

    runtime.abandon("test_cleanup");
}

#[test]
fn indeterminate_completion_does_not_starve_a_later_authoritative_result() {
    let (cancel, clock, timer) = no_op_client_runtime();
    let host = no_op_host(&cancel, &clock, &timer);
    let mut terminal_client = crate::client::Runtime::new(&host);

    let mut runtime = Runtime::default();

    let mut indeterminate = Pending::new(correlation(7), command("indeterminate"));
    indeterminate.starting_pending = false;
    indeterminate.completion = Some(Completion {
        kind: CompletionKind::Disconnected,
        correlation_id: Some(correlation(7)),
        incompatibility: None,
        missing_capabilities: crate::protocol::ProtocolCapabilities::default(),
        frame: None,
    });
    runtime.pending.push(indeterminate);

    let mut authoritative = Pending::new(correlation(8), command("authoritative"));
    authoritative.starting_pending = false;
    authoritative.completion = Some(Completion {
        kind: CompletionKind::Response,
        correlation_id: Some(correlation(8)),
        incompatibility: None,
        missing_capabilities: crate::protocol::ProtocolCapabilities::default(),
        frame: Some(start_response_frame(correlation(8), "terminal-b")),
    });
    runtime.pending.push(authoritative);

    let notice = runtime
        .next_notice(&mut terminal_client)
        .expect("the authoritative completion is reported");
    let correlation_id = notice.correlation_id();
    let phase = notice.phase();
    match &notice {
        Notice::Running {
            correlation_id,
            session_id,
            ..
        } => {
            assert_eq!(*correlation_id, correlation(8));
            assert_eq!(*session_id, session("terminal-b"));
        }
        other => panic!("expected a running notice, got {other:?}"),
    }
    runtime.acknowledge_notice(correlation_id, phase);

    assert_eq!(runtime.pending_count(), 1);
    assert_eq!(runtime.pending[0].correlation_id, correlation(7));
    assert!(runtime.next_notice(&mut terminal_client).is_none());

    runtime.abandon("test_cleanup");
}
