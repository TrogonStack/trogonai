use std::cell::Cell;
use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::clock::Clock;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, SequentialEntropy};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Entropy, Mode as FileMode, Timer};
use trogonai_harness_session::TurnAuthority;
use trogonai_harness_session::durable::DurableBytes;
use trogonai_harness_session::durable_state::{
    DurableSessionState, ProviderAttempts, RecoveryCheckpointDisposition, RecoveryToolState,
};
use trogonai_harness_session::loaded_writable::LoadedWritableSession;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::start::attach_loaded_writable_child_capability;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::{DurableSessionPreferences, WorkspaceRoot};
use trogonai_harness_subagent::limits::MAX_CANCELLATION_REASON_BYTES;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::execution::{ExecutionMemory, UserTurn};
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::{ModelId, ModelRecoveryAction, ModelRecoveryCause, Profile, ProviderId};

use super::*;

/// What `": "` costs, which is what a code and a detail are joined with.
///
/// Only the truncation test needs it now that the composition lives in
/// [`CancellationReason::diagnostic`], and a constant read from nowhere but
/// a test is a warning under this workspace's gate.
const SEPARATOR_BYTES: usize = 2;

const HOME: &str = "/home/ada";
const PROJECT: &str = "/projects/trogonai";

struct NoEntropy;

impl Entropy for NoEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(7);
    }
}

#[derive(Debug)]
struct Settings;

#[async_trait::async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        preferences()
    }
}

pub(super) struct Harness {
    fixed: FixedClock,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: NoEntropy,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
    started_at_ms: Cell<i64>,
}

impl Harness {
    pub(super) fn new() -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            fixed: clock.clone(),
            clock: Arc::new(clock),
            timer: Arc::new(timer),
            entropy: NoEntropy,
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
            started_at_ms: Cell::new(100),
        }
    }

    /// Moves the clock a turn reads its own stamps from, so a test can still
    /// name the exact moment a write should land on.
    pub(super) fn advance(&self, by: Duration) {
        self.fixed.advance(by);
    }

    fn next_started_at(&self) -> UnixMillis {
        let at = self.started_at_ms.get();
        self.started_at_ms.set(at + 1);
        UnixMillis::new(at)
    }

    pub(super) fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }

    /// The one tracer this harness hands out, so a turn's own handle and the
    /// one its host carries are provably the same object.
    pub(super) fn tracer(&self) -> Arc<Tracer> {
        Arc::clone(&self.tracer)
    }
}

fn preferences() -> DurableSessionPreferences {
    DurableSessionPreferences {
        provider: None,
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        model: ModelId::new("session/default").expect("a model name"),
        effort: ReasoningEffort::Auto,
        fast_mode: false,
    }
}

pub(super) fn store_in(home: &Arc<MemoryPrivateDir>) -> SessionStore {
    let root =
        block_on(SessionsRoot::from_home(home.as_ref(), HOME, OpenMode::Writable)).expect("a root under a fresh home");
    SessionStore::new(
        root,
        WorkspaceRoot::new(PROJECT).expect("an absolute root"),
        Arc::new(Settings),
    )
}

pub(super) fn opened(store: &SessionStore, harness: &Harness, id: &str) -> LoadedWritableSession {
    let mut session = block_on(store.root().start_conversation_session(
        DurableSessionState::new(
            SessionId::new(id).expect("a session id"),
            store.workspace_root().clone(),
            harness.next_started_at(),
            preferences(),
        ),
        &Options::default(),
        &harness.host(),
    ))
    .expect("a fresh conversation session");
    block_on(attach_loaded_writable_child_capability(
        store.root().display_root(),
        &mut session,
    ))
    .expect("a child hold beside the session");
    session
}

pub(super) fn home() -> Arc<MemoryPrivateDir> {
    let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    home.put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
    home
}

pub(crate) fn checkpoint() -> RecoveryCheckpoint {
    RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::new(4).expect("a turn"),
        user: UserTurn::new("keep going"),
        assistant_source: DurableBytes::new("as far as it got"),
        execution: ExecutionMemory::default(),
        cause: ModelRecoveryCause::NetworkInterrupted,
        action: ModelRecoveryAction::ContinuingResponse,
        tool_state: RecoveryToolState::Uncertain,
        authority: TurnAuthority::new(
            ProviderId::Gateway,
            ModelId::new("anthropic/claude-sonnet-4").expect("a model"),
        ),
        requested_fast_mode: true,
        fast_mode: false,
        attempts: ProviderAttempts::restored(NonZeroUsize::new(3).expect("three"), 1, true)
            .expect("a budget that adds up"),
    }
}

fn turn() -> HistoryTurn {
    AssistantHistoryTurn::new(UserTurn::new("fix the build"), "fixed").into()
}

fn work() -> WorkId {
    WorkId::new("r-work").expect("a work id")
}

#[test]
fn the_first_reason_a_turn_stopped_is_the_one_it_keeps() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let mut session = opened(&store, &harness, "child");
    let host = harness.host();
    let options = Options::default();
    let context = TurnContext::new(
        &mut session,
        8,
        SessionWrite {
            options: &options,
            host: &host,
        },
        harness.tracer(),
    )
    .expect("a turn over a fresh session");

    assert!(context.failure_diagnostic().is_none());
    context.set_failure_diagnostic("cancelled", "the person asked");
    context.set_failure_diagnostic("failed", "the provider gave up");

    assert_eq!(
        context.failure_diagnostic().map(CancellationReason::as_str),
        Some("cancelled: the person asked")
    );
}

#[test]
fn a_detail_that_is_not_model_safe_is_dropped_and_the_code_stands_alone() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let mut session = opened(&store, &harness, "child");
    let host = harness.host();
    let options = Options::default();
    let context = TurnContext::new(
        &mut session,
        8,
        SessionWrite {
            options: &options,
            host: &host,
        },
        harness.tracer(),
    )
    .expect("a turn over a fresh session");

    context.set_failure_diagnostic("failed", "a detail\0with a nul in it");

    assert_eq!(
        context.failure_diagnostic().map(CancellationReason::as_str),
        Some("failed")
    );
}

#[test]
fn a_detail_longer_than_the_reason_will_hold_is_cut_rather_than_refused() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let mut session = opened(&store, &harness, "child");
    let host = harness.host();
    let options = Options::default();
    let context = TurnContext::new(
        &mut session,
        8,
        SessionWrite {
            options: &options,
            host: &host,
        },
        harness.tracer(),
    )
    .expect("a turn over a fresh session");

    let code = "failed";
    context.set_failure_diagnostic(code, &"d".repeat(MAX_CANCELLATION_REASON_BYTES * 2));

    let kept = context.failure_diagnostic().expect("a reason").as_str().to_owned();
    assert!(kept.len() <= MAX_CANCELLATION_REASON_BYTES);
    assert_eq!(
        kept.len(),
        code.len() + SEPARATOR_BYTES + (MAX_CANCELLATION_REASON_BYTES - code.len() - SEPARATOR_BYTES)
    );
    assert!(kept.starts_with("failed: dddd"));
}

#[test]
fn an_empty_code_with_no_usable_detail_records_no_reason_at_all() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let mut session = opened(&store, &harness, "child");
    let host = harness.host();
    let options = Options::default();
    let context = TurnContext::new(
        &mut session,
        8,
        SessionWrite {
            options: &options,
            host: &host,
        },
        harness.tracer(),
    )
    .expect("a turn over a fresh session");

    context.set_failure_diagnostic("", "\0");

    assert!(context.failure_diagnostic().is_none());
}

#[test]
fn a_turn_with_no_resolver_will_not_say_what_its_child_may_do() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let mut session = opened(&store, &harness, "child");
    let host = harness.host();
    let options = Options::default();
    let context = TurnContext::new(
        &mut session,
        8,
        SessionWrite {
            options: &options,
            host: &host,
        },
        harness.tracer(),
    )
    .expect("a turn over a fresh session");

    assert_eq!(
        block_on(context.resolve_live_authority()),
        Err(ResolveError::HostAuthorityUnavailable)
    );
}

#[test]
fn a_child_reply_is_durable_before_its_turn_and_does_not_charge_its_parent() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let mut child = opened(&store, &harness, "usage-child");
    let parent = opened(&store, &harness, "usage-parent");
    let reply = trogonai_harness_session::reply_usage::ReplyUsage {
        id: trogonai_harness_session::event_log::EventIdentifier::from_bytes([88; 16]),
        usage: trogonai_harness_types::ProviderUsage {
            input_tokens: Some(7),
            output_tokens: Some(0),
            cache_read_tokens: Some(0),
            cache_write_tokens: None,
            reasoning_tokens: None,
            charged_micros: None,
        },
    };
    let host = harness.host();
    let options = Options::default();
    {
        let mut context = TurnContext::new(
            &mut child,
            8,
            SessionWrite {
                options: &options,
                host: &host,
            },
            harness.tracer(),
        )
        .unwrap();
        block_on(context.record_reply_usage(reply.clone())).unwrap();
        block_on(context.record_reply_usage(reply.clone())).unwrap();
        assert!(context.session_runtime().history().is_empty());
    }
    assert_eq!(child.state().reply_usage.total(), reply.usage);
    assert_eq!(child.state().reply_usage.receipts().len(), 1);
    assert_eq!(
        parent.state().reply_usage.total(),
        trogonai_harness_types::ProviderUsage::default()
    );
    assert_eq!(parent.state().total_input_tokens, 0);
}

#[test]
fn a_committed_turn_reaches_both_the_running_history_and_the_session() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let mut session = opened(&store, &harness, "child");
    let host = harness.host();
    let options = Options::default();
    let write = SessionWrite {
        options: &options,
        host: &host,
    };
    let mut context = TurnContext::new(&mut session, 8, write, harness.tracer()).expect("a turn over a fresh session");

    harness.advance(Duration::from_millis(200));
    block_on(context.commit(
        &work(),
        turn(),
        TurnUsage {
            total_input_tokens: 11,
            total_output_tokens: 7,
        },
    ))
    .expect("a turn the session takes");

    assert_eq!(context.session_runtime().history().len(), 1);
    assert_eq!(
        context.loaded.state().updated_at,
        UnixMillis::new(200),
        "the frame is stamped by the turn's own clock, so a caller cannot \
             hand it a moment that disagrees with the turn's other writes"
    );
    drop(context);
    assert_eq!(session.state().total_input_tokens, 11);
    assert_eq!(session.state().total_output_tokens, 7);
    assert!(
        session.state().history.turns().is_empty(),
        "conversation commits land in the log; durable state history is reloaded on resume"
    );
}

#[test]
fn totals_only_child_commit_survives_conversation_replay_without_reply_receipts() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let mut session = opened(&store, &harness, "totals-only-child");
    let id = session.state().id.clone();
    let host = harness.host();
    let options = Options::default();
    {
        let mut context = TurnContext::new(
            &mut session,
            8,
            SessionWrite {
                options: &options,
                host: &host,
            },
            harness.tracer(),
        )
        .unwrap();
        let usage = TurnUsage {
            total_input_tokens: 17,
            total_output_tokens: 5,
        };
        block_on(context.commit(&work(), turn(), usage)).unwrap();
        assert!(context.committed());
        assert_eq!(context.session_runtime().history().len(), 1);
        assert_eq!(
            block_on(context.commit(&work(), turn(), usage)),
            Err(CommitError::TurnAlreadyCommitted)
        );
    }
    assert_eq!(session.state().total_input_tokens, 17);
    assert_eq!(session.state().total_output_tokens, 5);
    assert!(session.state().reply_usage.is_empty());
    drop(session);

    let resume = trogonai_harness_session::store_types::ResumeOptions {
        allow_large_legacy: false,
        seed_preferences: Some(preferences()),
        log: Options::default(),
        keep_recorded_workspace: false,
    };
    for _ in 0..2 {
        let detail = block_on(store.load_read_only_detail(&id, &resume, &host)).unwrap();
        assert_eq!(
            detail.storage_format,
            trogonai_harness_session::store_types::StorageFormat::Conversation
        );
        assert_eq!(detail.state.history.turns().len(), 1);
        assert_eq!(detail.state.last_subagent_work_id, Some(work()));
        assert!(detail.state.reply_usage.is_empty());
        assert_eq!(
            (detail.state.total_input_tokens, detail.state.total_output_tokens),
            (17, 5)
        );
    }
}

#[test]
fn a_turn_commits_once_and_the_second_attempt_is_refused() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let mut session = opened(&store, &harness, "child");
    let host = harness.host();
    let options = Options::default();
    let write = SessionWrite {
        options: &options,
        host: &host,
    };
    let mut context = TurnContext::new(&mut session, 8, write, harness.tracer()).expect("a turn over a fresh session");

    assert!(!context.committed());
    block_on(context.commit(&work(), turn(), TurnUsage::default())).expect("a turn the session takes");
    assert!(
        context.committed(),
        "a run is graded by whether the turn behind it wrote a frame"
    );

    assert_eq!(
        block_on(context.commit(&work(), turn(), TurnUsage::default())),
        Err(CommitError::TurnAlreadyCommitted)
    );
}

#[test]
fn a_recovery_checkpoint_is_written_down_and_read_back_by_the_next_turn() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let mut session = opened(&store, &harness, "child");
    let host = harness.host();
    let options = Options::default();
    let write = SessionWrite {
        options: &options,
        host: &host,
    };
    let mut context = TurnContext::new(&mut session, 8, write, harness.tracer()).expect("a turn over a fresh session");

    assert!(context.snapshot_recovery_checkpoint().is_none());
    harness.advance(Duration::from_millis(300));
    block_on(context.set_recovery_checkpoint(checkpoint())).expect("a checkpoint the session takes");

    assert_eq!(context.snapshot_recovery_checkpoint(), Some(checkpoint()));
    assert_eq!(context.loaded.state().updated_at, UnixMillis::new(300));
}

/// The number a turn opened over `session` runs as.
fn turn_id_over(session: &mut LoadedWritableSession, harness: &Harness, host: &SessionHost<'_>) -> TurnId {
    let write = SessionWrite {
        options: &Options::default(),
        host,
    };
    TurnContext::new(session, 8, write, harness.tracer())
        .expect("a turn over the session")
        .turn_id()
}

/// The number is all that separates two turns of one child in an MCP call's idempotency key, and
/// interrupted work can run again from the start under the id it had.
#[test]
fn two_turns_that_resume_nothing_have_different_numbers() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let mut session = opened(&store, &harness, "child");
    let entropy = SequentialEntropy::new();
    let host = SessionHost {
        entropy: &entropy,
        ..harness.host()
    };

    let first = turn_id_over(&mut session, &harness, &host);
    let second = turn_id_over(&mut session, &harness, &host);

    assert_ne!(first.get(), 0, "a checkpoint cannot hold zero");
    assert_ne!(first, second);
}

/// Checkpoints written before child turns drew their own number all hold 1.
#[test]
fn a_turn_that_resumes_a_checkpoint_keeps_the_number_in_it() {
    let home = home();
    let store = store_in(&home);
    let harness = Harness::new();
    let host = harness.host();

    for number in [1, u64::MAX] {
        let mut session = opened(&store, &harness, &format!("child-{number}"));
        let write = SessionWrite {
            options: &Options::default(),
            host: &host,
        };
        let mut interrupted =
            TurnContext::new(&mut session, 8, write, harness.tracer()).expect("a turn over a fresh session");
        block_on(interrupted.set_recovery_checkpoint(RecoveryCheckpoint {
            turn_id: NonZeroU64::new(number).expect("a turn"),
            ..checkpoint()
        }))
        .expect("a checkpoint the session takes");
        drop(interrupted);

        assert_eq!(turn_id_over(&mut session, &harness, &host), TurnId::new(number));
    }
}
