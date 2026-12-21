use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_session::TurnAuthority;
use trogonai_harness_session::durable_state::RecoveryCheckpointDisposition;
use trogonai_harness_session::layout::WorkspaceRoot as SessionWorkspaceRoot;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::{
    DurableBytes, DurableSessionPreferences, EVENT_FRAME_MAX_BYTES, ProviderAttempts, RecoveryToolState,
};
use trogonai_harness_types::{
    EffortName, ExecutionMemory, ModelId, ModelRecoveryAction, ModelRecoveryCause, ProviderId, ReasoningEffort,
    SessionId, UserTurn,
};

use super::*;
use crate::prompt::context::CapturedTurnPolicy;
use crate::prompt_seam::PromptRequest;
use futures_util::FutureExt;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_types::ModeId;

struct Harness {
    clock: Arc<dyn trogonai_harness_host::Clock>,
    timer: FixedTimer,
    entropy: FixedEntropy,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Harness {
    fn new() -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            clock: Arc::new(clock),
            timer,
            entropy: FixedEntropy::zeroed(),
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
        }
    }

    fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: &self.timer,
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }
}

fn initial_state() -> DurableSessionState {
    DurableSessionState::new(
        SessionId::new("s1").expect("a static session id"),
        SessionWorkspaceRoot::new("/w").expect("an absolute workspace root"),
        UnixMillis::new(0),
        DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("r-model").expect("a model name"),
            effort: ReasoningEffort::Named(EffortName::new("medium").expect("an effort level")),
            fast_mode: true,
        },
    )
}

fn checkpoint(text: &str) -> RecoveryCheckpoint {
    RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: std::num::NonZeroU64::new(1).expect("nonzero"),
        user: UserTurn::new(text),
        assistant_source: DurableBytes::new(Vec::new()),
        execution: ExecutionMemory::default(),
        cause: ModelRecoveryCause::NetworkInterrupted,
        action: ModelRecoveryAction::Paused,
        tool_state: RecoveryToolState::None,
        authority: TurnAuthority::new(ProviderId::Gateway, ModelId::new("r-model").expect("a model name")),
        requested_fast_mode: false,
        fast_mode: false,
        attempts: ProviderAttempts::new(std::num::NonZeroUsize::new(3).expect("nonzero")),
    }
}

fn writable_session(harness: &Harness) -> NativeWritableSession {
    let dir = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR);
    let store = PrivateStore::new(dir);
    let root = SessionsRoot::over(store, "/home/ada", OpenMode::Writable);
    NativeWritableSession::from_conversation(
        block_on(root.start_conversation_session(initial_state(), &Options::default(), &harness.host()))
            .expect("a fresh session starts writable"),
    )
}

#[test]
fn a_checkpoint_small_enough_to_fit_is_kept_as_its_own_frame() {
    let harness = Harness::new();
    let mut writable = writable_session(&harness);
    let active = crate::fixture::active_session();
    let options = Options::default();

    block_on(set_recovery_checkpoint(
        &active,
        &mut writable,
        checkpoint("hello"),
        FailedTailDisposition::RetryExpectedTail,
        &options,
        &harness.host(),
    ))
    .expect("a small checkpoint is appended");
}

#[test]
fn a_checkpoint_too_large_for_one_frame_is_folded_into_a_state_replacement() {
    let harness = Harness::new();
    let mut writable = writable_session(&harness);
    let active = crate::fixture::active_session();
    let options = Options::default();
    let oversized = "x".repeat(EVENT_FRAME_MAX_BYTES);

    block_on(set_recovery_checkpoint(
        &active,
        &mut writable,
        checkpoint(&oversized),
        FailedTailDisposition::RetryExpectedTail,
        &options,
        &harness.host(),
    ))
    .expect("the oversized checkpoint is folded into a replacement instead of failing");

    assert!(
        writable.state().recovery_checkpoint.is_some(),
        "the replacement carries the checkpoint the frame could not"
    );
}

#[test]
fn clearing_a_replacement_drops_whatever_checkpoint_the_session_carried() {
    let harness = Harness::new();
    let mut writable = writable_session(&harness);
    let active = crate::fixture::active_session();
    let options = Options::default();

    block_on(set_recovery_checkpoint(
        &active,
        &mut writable,
        checkpoint("hello"),
        FailedTailDisposition::RetryExpectedTail,
        &options,
        &harness.host(),
    ))
    .expect("a small checkpoint is appended");

    block_on(commit_acp_state_replacement(
        &active,
        &mut writable,
        true,
        &options,
        &harness.host(),
    ))
    .expect("the replacement commits");

    assert_eq!(
        writable.state().recovery_checkpoint,
        None,
        "the replacement was asked to clear the checkpoint"
    );
}

#[test]
fn a_replacement_that_keeps_the_checkpoint_leaves_it_in_place() {
    let harness = Harness::new();
    let mut writable = writable_session(&harness);
    let active = crate::fixture::active_session();
    let options = Options::default();

    block_on(set_recovery_checkpoint(
        &active,
        &mut writable,
        checkpoint("hello"),
        FailedTailDisposition::RetryExpectedTail,
        &options,
        &harness.host(),
    ))
    .expect("a small checkpoint is appended");

    block_on(commit_acp_state_replacement(
        &active,
        &mut writable,
        false,
        &options,
        &harness.host(),
    ))
    .expect("the replacement commits");

    assert!(
        writable.state().recovery_checkpoint.is_some(),
        "the replacement was not asked to clear the checkpoint"
    );
}

fn context_over(log: crate::active_session::SessionLog) -> AcpContext<OfflineTransport> {
    let mut state = crate::fixture::server_state();
    let mut session = crate::fixture::active_session();
    session.log = log;
    state.active_session = Some(session);
    let handles = state.prompt_handles().expect("a session to run in");
    AcpContext::new(
        handles,
        CapturedTurnPolicy::captured_from(&PromptRequest {
            input: Default::default(),
            id: None,
            params: None,
            mode: ModeId::new("inspect").expect("valid mode id"),
            permission_mode: PermissionMode::Ask,
        }),
    )
}

#[test]
fn a_session_writer_check_waits_for_the_session_write_lock() {
    let harness = Harness::new();
    let context = context_over(crate::active_session::SessionLog::writable(writable_session(&harness)));
    let held = block_on(context.handles().session.log.lock());
    let mut confirming = Box::pin(context.confirm_session_writer());

    assert!(
        confirming.as_mut().now_or_never().is_none(),
        "the check read the session while a commit held it"
    );
    drop(held);

    block_on(confirming).expect("the session is still this run's to write");
}

#[test]
fn a_parked_session_fails_the_writer_check() {
    let harness = Harness::new();
    let context = context_over(crate::active_session::SessionLog::writable(writable_session(&harness)));
    block_on(context.handles().session.log.lock())
        .as_mut()
        .expect("a writable log")
        .log_mut()
        .park();

    let refused = block_on(context.confirm_session_writer());

    assert!(matches!(refused, Err(LoadedWritableError::WriterParked)));
}

#[test]
fn an_unsaved_session_has_no_writer_to_lose() {
    let context = context_over(crate::active_session::SessionLog::absent());

    block_on(context.confirm_session_writer()).expect("nothing to lose");
}

fn steered_context(harness: &Harness, texts: &[&str]) -> AcpContext<OfflineTransport> {
    let context = context_over(crate::active_session::SessionLog::writable(writable_session(harness)));
    let session = &context.handles().session;
    session.steering.begin(trogonai_harness_types::TurnId::new(1));
    for text in texts {
        let id = trogonai_harness_contracts::OperationId::new(text.replace(' ', "-")).expect("an id");
        session.steering.admit(id.clone(), id, (*text).to_owned());
    }
    context
}

fn kept_steers(context: &AcpContext<OfflineTransport>) -> Vec<String> {
    block_on(context.handles().session.log.lock())
        .as_ref()
        .and_then(|writable| writable.state().recovery_checkpoint.clone())
        .map(|checkpoint| {
            checkpoint
                .execution
                .steering
                .into_iter()
                .map(|steer| steer.text)
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn a_checkpoint_the_turn_writes_keeps_the_steers_it_has_not_placed() {
    let harness = Harness::new();
    let context = steered_context(&harness, &["use tabs", "be brief"]);

    block_on(context.set(checkpoint("hello"))).expect("the checkpoint is kept");

    assert_eq!(kept_steers(&context), ["use tabs", "be brief"]);
}

#[test]
fn a_steer_is_kept_in_the_checkpoint_already_saved() {
    let harness = Harness::new();
    let context = steered_context(&harness, &[]);
    block_on(context.set(checkpoint("hello"))).expect("the checkpoint is kept");
    let handles = context.handles();

    block_on(keep_steer(&handles.session, &handles.host, "use tabs")).expect("the steer is kept");

    assert_eq!(kept_steers(&context), ["use tabs"]);
}

#[test]
fn a_steer_during_a_commit_is_refused_rather_than_waited_for() {
    let harness = Harness::new();
    let context = steered_context(&harness, &[]);
    let handles = context.handles();
    let _held = block_on(handles.session.log.lock());

    let refused = block_on(keep_steer(&handles.session, &handles.host, "use tabs"));

    assert!(matches!(refused, Err(SteerNotKeptError::Busy)));
}
