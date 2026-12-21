use std::num::NonZeroU64;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_root::memory::MemoryPrivateRoots;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CurrentProcess, CurrentProcessError, NoHostLauncher, NoPrivateListeners, UserId};

use super::*;
use crate::attention::ActorRole;
use crate::authority::{AuthorityClaim, AuthorityGeneration, HolderProof, Principal, TerminalLifetime, TransportRole};
use crate::client::{ClientHost, Completion};
use crate::cursor::RawCursor;
use crate::message::{CorrelationId, HostMessage, MessageEnvelope, MessageKind};
use crate::protocol::{CURRENT_PROTOCOL_REVISION, ProtocolHello, ProtocolRange};
use crate::request::{ListFilters, ReadRequest};
use crate::result::{ActionResult, ListResult};
use crate::shell::Backend;
use crate::text::AuthorityText;

const FAKE_HOME: &str = "/Homes/fake";

struct FakeCurrentProcess(UserId);

#[async_trait]
impl CurrentProcess for FakeCurrentProcess {
    fn user(&self) -> Result<UserId, CurrentProcessError> {
        Ok(self.0)
    }
}

fn correlation(value: u64) -> CorrelationId {
    CorrelationId::new(NonZeroU64::new(value).expect("a correlation counts from one"))
}

fn session() -> SessionId {
    SessionId::new("r-terminal").expect("a session name")
}

fn a_claim() -> AuthorityClaim {
    AuthorityClaim {
        principal: Principal {
            profile_user: AuthorityText::new("profile-user").expect("a profile"),
            durable_session_id: SessionId::new("terminal-owner").expect("a session name"),
            workspace_root: AuthorityText::new("/workspace").expect("a workspace"),
            cwd: AuthorityText::new("/workspace/project").expect("a directory"),
            transport_role: TransportRole::Interactive,
            backend: Backend::Native,
            lifetime: TerminalLifetime::Session,
        },
        actor: ActorRole::Agent,
        generation: AuthorityGeneration::first(),
        proof: HolderProof::new([7; 32]).expect("bytes nobody else can guess"),
        process_owner: None,
    }
}

fn an_empty_listing() -> ActionOutcome {
    ActionOutcome::Success(ActionResult::List(
        ListResult::new(Vec::new()).expect("an empty listing fits"),
    ))
}

fn response_frame(outcome: ActionOutcome) -> HostMessage {
    let envelope = MessageEnvelope::new(
        CURRENT_PROTOCOL_REVISION,
        MessageKind::Response {
            correlation_id: correlation(1),
            action: outcome.action(),
        },
        ProtocolCapabilities::from_bits(0),
        &[],
    )
    .expect("a response envelope this build reads");
    HostMessage::new(envelope, MessagePayload::Response(Box::new(outcome)))
        .expect("a response envelope carrying a response")
}

fn hello_frame() -> HostMessage {
    let hello = ProtocolHello::new(
        ProtocolRange::LOCAL,
        ProtocolCapabilities::KNOWN,
        ProtocolCapabilities::from_bits(0),
    )
    .expect("a hello is always internally consistent");
    let envelope = MessageEnvelope::new(
        CURRENT_PROTOCOL_REVISION,
        MessageKind::Hello,
        ProtocolCapabilities::from_bits(0),
        &[],
    )
    .expect("a hello envelope this build reads");
    HostMessage::new(envelope, MessagePayload::Hello(hello)).expect("a hello envelope carrying a hello")
}

fn completion(kind: CompletionKind, frame: Option<HostMessage>) -> Completion {
    Completion {
        kind,
        correlation_id: Some(correlation(1)),
        incompatibility: None,
        missing_capabilities: ProtocolCapabilities::from_bits(0),
        frame,
    }
}

fn structured(outcome: ActionOutcome) -> StructuredError {
    match outcome {
        ActionOutcome::Failure(failure) => failure,
        ActionOutcome::Success(_) => panic!("this outcome was meant to be a failure"),
    }
}

#[test]
fn a_lost_connection_is_worth_retrying_only_for_what_cannot_have_happened_already() {
    assert!(!disconnected_action_is_retryable(Action::Start));
    assert!(!disconnected_action_is_retryable(Action::Write));
    assert!(!disconnected_action_is_retryable(Action::Signal));
    assert!(!disconnected_action_is_retryable(Action::Close));
    assert!(disconnected_action_is_retryable(Action::List));
    assert!(disconnected_action_is_retryable(Action::Wait));
}

#[test]
fn the_hosts_own_answer_is_what_a_caller_gets_back() {
    let outcome = outcome_of(
        Action::List,
        None,
        &completion(CompletionKind::Response, Some(response_frame(an_empty_listing()))),
    );

    assert_eq!(outcome, an_empty_listing());
}

#[test]
fn a_frame_that_answers_nothing_is_the_two_sides_disagreeing_rather_than_a_lost_session() {
    let outcome = outcome_of(
        Action::List,
        None,
        &completion(CompletionKind::Response, Some(hello_frame())),
    );

    assert_eq!(structured(outcome).code, StructuredErrorCode::ProtocolIncompatible);
    assert_eq!(
        structured(outcome_of(
            Action::List,
            None,
            &completion(CompletionKind::Response, None)
        ))
        .code,
        StructuredErrorCode::ProtocolIncompatible,
        "a response that carries no frame answers nothing either"
    );
}

#[test]
fn a_lost_connection_names_the_session_it_was_lost_for_and_says_whether_to_ask_again() {
    let read = structured(outcome_of(
        Action::Read,
        Some(session()),
        &completion(CompletionKind::Disconnected, None),
    ));

    assert_eq!(read.code, StructuredErrorCode::SessionLost);
    assert_eq!(read.session_id, Some(session()));
    assert!(read.retryable);

    let write = structured(outcome_of(
        Action::Write,
        Some(session()),
        &completion(CompletionKind::Disconnected, None),
    ));

    assert_eq!(write.code, StructuredErrorCode::SessionLost);
    assert!(!write.retryable);
}

#[test]
fn a_host_that_cannot_sign_a_whole_process_tree_is_unsupported_rather_than_incompatible() {
    let mut short = completion(CompletionKind::Unavailable, None);
    short.missing_capabilities = ProtocolCapabilities::COMPLETE_PROCESS_TREE_SIGNALS;

    assert_eq!(
        structured(outcome_of(Action::Signal, Some(session()), &short)).code,
        StructuredErrorCode::UnsupportedHost
    );
    assert_eq!(
        structured(outcome_of(
            Action::Signal,
            Some(session()),
            &completion(CompletionKind::Unavailable, None)
        ))
        .code,
        StructuredErrorCode::ProtocolIncompatible,
        "a host short of something else is only incompatible"
    );
}

#[test]
fn a_called_off_exchange_is_reported_as_called_off() {
    assert_eq!(
        structured(outcome_of(
            Action::Wait,
            Some(session()),
            &completion(CompletionKind::Cancelled, None)
        ))
        .code,
        StructuredErrorCode::Cancelled
    );
}

#[test]
fn a_refused_admission_is_reported_as_what_refused_it() {
    assert_eq!(
        map_admission_error(AdmissionError::QueueFull),
        StructuredErrorCode::CapacityExceeded
    );
    assert_eq!(
        map_admission_error(AdmissionError::TerminalUnavailable),
        StructuredErrorCode::UnsupportedHost
    );
    assert_eq!(
        map_admission_error(AdmissionError::RuntimeStopping),
        StructuredErrorCode::ProtocolIncompatible
    );
    assert_eq!(
        map_admission_error(AdmissionError::WorkerStartFailed),
        StructuredErrorCode::ProtocolIncompatible
    );
    assert_eq!(
        map_admission_error(AdmissionError::DuplicateCorrelation),
        StructuredErrorCode::ProtocolIncompatible
    );
}

#[test]
fn an_action_that_shows_no_authority_is_refused_without_being_sent() {
    let cancel = CancelToken::new();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let environment = MapEnvironment::default().with("HOME", FAKE_HOME);
    let home = MemoryPrivateDir::new();
    let roots = MemoryPrivateRoots::new().with_root(
        FAKE_HOME,
        Arc::clone(&home) as Arc<dyn trogonai_harness_host::PrivateDirHandle>,
    );
    let current_process = FakeCurrentProcess(UserId::new(501));
    let host = ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &NoPrivateListeners,
        process_provider: &UnavailableProcesses,
        host_launcher: &NoHostLauncher,
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
    };
    let mut runtime = crate::client::Runtime::new(&host);

    let outcome = futures_executor::block_on(execute(&mut runtime, None, ActionRequest::List(ListFilters::default())));

    assert_eq!(structured(outcome).code, StructuredErrorCode::InvalidRequest);
}

#[test]
fn an_action_the_host_could_not_be_reached_for_comes_back_as_a_lost_session() {
    let cancel = CancelToken::new();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let environment = MapEnvironment::default().with("HOME", FAKE_HOME);
    let home = MemoryPrivateDir::new();
    let roots = MemoryPrivateRoots::new().with_root(
        FAKE_HOME,
        Arc::clone(&home) as Arc<dyn trogonai_harness_host::PrivateDirHandle>,
    );
    let current_process = FakeCurrentProcess(UserId::new(501));
    let host = ClientHost {
        roots: &roots,
        current_process: &current_process,
        environment: &environment,
        listeners: &NoPrivateListeners,
        process_provider: &UnavailableProcesses,
        host_launcher: &NoHostLauncher,
        clock: &clock,
        timer: &timer,
        cancel: &cancel,
    };
    let mut runtime = crate::client::Runtime::new(&host);

    let outcome = futures_executor::block_on(execute(
        &mut runtime,
        Some(&cancel),
        ActionRequest::Read(ReadRequest {
            session_id: session(),
            cursor: RawCursor::new(NonZeroU64::new(1).expect("a segment past zero"), 0),
            authority: Some(a_claim()),
        }),
    ));

    let failure = structured(outcome);
    assert_eq!(failure.code, StructuredErrorCode::SessionLost);
    assert_eq!(failure.session_id, Some(session()));
    assert!(failure.retryable);
}
