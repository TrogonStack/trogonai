//! What a subagent tool host does about recovering a tree and about the
//! operation identity behind an approval.
//!
//! These drive the real [`Runtime`] over a real session store, because the
//! behavior being pinned is what it leaves behind rather than what it returns:
//! a pass that half-worked has to leave the host willing to try again, and a
//! pass that worked has to leave it unwilling to.

#![allow(clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::sync::{Arc, Mutex};

use futures_executor::block_on;

use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Mode as FileMode, Timer};
use trogonai_harness_images::SnapshotUnavailableError;
use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::log::Options as SessionLogOptions;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::resume::LegacyImageRepair;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::store_types::ResumeOptions;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::{DurableSessionPreferences, WorkspaceRoot};
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ModelId, Profile, SessionId, ToolName};

use trogonai_harness_mcp::access_policy::View;
use trogonai_harness_permissions::{PermissionRuleSet, SessionGrants, SessionPermissions};
use trogonai_harness_subagent::authority::{HostAuthority, HostAuthorityInput, HostResolveError, HostResolver};
use trogonai_harness_subagent::execution::recovery::{RecoveryError, RecoveryReport};
use trogonai_harness_subagent::tool_host::recovery::RecoveryState;

use trogonai_harness_agent::subagent_execution::owner::ResumeAccess;
use trogonai_harness_agent::subagent_execution::tool_host_runtime::recovery::TreeRecovery;
use trogonai_harness_agent::subagent_execution::tool_host_runtime::runtime::{ChildSessionStart, Runtime};

const HOME: &str = "/home/ada";
const PROJECT: &str = "/projects/trogonai";
const ROOT: &str = "root-session";

struct SameEntropy;

impl Entropy for SameEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(7);
    }
}

#[derive(Debug)]
struct Settings;

#[async_trait::async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("rust/test1").expect("a model name"),
            effort: ReasoningEffort::Auto,
            fast_mode: false,
        }
    }
}

struct AlwaysAuthorized;

impl HostResolver for AlwaysAuthorized {
    fn resolve(&self, _root_id: &SessionId) -> Result<HostAuthority, HostResolveError> {
        Ok(HostAuthority::capture(HostAuthorityInput {
            tools: vec![ToolName::new("run_command").expect("a tool name")],
            integrations: Vec::new(),
            rules: PermissionRuleSet::new(Vec::new()),
            grants: SessionGrants::new(),
            permission_state: SessionPermissions::new(),
            mcp_view: None::<View>,
        }))
    }
}

/// A host whose parts never move, so a test reads what the code did rather than
/// what the clock did.
struct Harness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: SameEntropy,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
    store: SessionStore,
}

impl Harness {
    fn new() -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
        home.put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
            .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
        let root = futures_executor::block_on(SessionsRoot::from_home(home.as_ref(), HOME, OpenMode::Writable))
            .expect("a root under a fresh home");
        Self {
            clock: Arc::new(clock),
            timer: Arc::new(timer),
            entropy: SameEntropy,
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
            store: SessionStore::new(
                root,
                WorkspaceRoot::new(PROJECT).expect("an absolute root"),
                Arc::new(Settings),
            ),
        }
    }

    fn child_session_start(&self) -> ChildSessionStart {
        ChildSessionStart {
            options: SessionLogOptions::default(),
            wait: HeldCommitWait {
                within: std::time::Duration::from_millis(2000),
                clock: Arc::clone(&self.clock),
                timer: Arc::clone(&self.timer),
                cancel: self.cancel.clone(),
            },
        }
    }

    fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }
}

/// A tree walk that answers with whatever the test told it to, and counts how
/// many times it was asked.
struct ScriptedRecovery {
    answers: Mutex<Vec<Result<RecoveryReport, RecoveryError>>>,
    calls: Mutex<usize>,
}

impl ScriptedRecovery {
    fn answering(answers: Vec<Result<RecoveryReport, RecoveryError>>) -> Self {
        Self {
            answers: Mutex::new(answers),
            calls: Mutex::new(0),
        }
    }

    fn calls(&self) -> usize {
        *self.calls.lock().expect("no test panics while holding this")
    }
}

#[async_trait::async_trait(?Send)]
impl TreeRecovery for ScriptedRecovery {
    async fn recover_tree(
        &mut self,
        _access: &ResumeAccess<'_>,
        _host: &SessionHost<'_>,
        _root_id: &SessionId,
        _timestamp_ms: UnixMillis,
    ) -> Result<RecoveryReport, RecoveryError> {
        *self.calls.lock().expect("no test panics while holding this") += 1;
        let mut answers = self.answers.lock().expect("no test panics while holding this");
        assert!(!answers.is_empty(), "the pass was asked for once too often");
        answers.remove(0)
    }
}

/// Repairs no legacy image, which is every image these trees hold.
struct NoImages;

#[async_trait::async_trait(?Send)]
impl LegacyImageRepair for NoImages {
    async fn capture(
        &self,
        _images_dir: &Path,
        _attachment: &ImageAttachment,
    ) -> Result<ImageAttachment, SnapshotUnavailableError> {
        Err(SnapshotUnavailableError)
    }

    async fn discard(&self, _path: &str) {}
}

fn resume_options() -> ResumeOptions {
    ResumeOptions {
        allow_large_legacy: false,
        seed_preferences: None,
        log: SessionLogOptions::default(),
        keep_recorded_workspace: false,
    }
}

fn reconciled() -> Result<RecoveryReport, RecoveryError> {
    Ok(RecoveryReport::default())
}

fn incomplete() -> Result<RecoveryReport, RecoveryError> {
    Ok(RecoveryReport {
        sessions_external_busy: 1,
        ..RecoveryReport::default()
    })
}

fn runtime<'call>(
    harness: &'call Harness,
    host: &'call SessionHost<'call>,
    authority: &'call AlwaysAuthorized,
    start: &'call ChildSessionStart,
) -> Runtime<'call> {
    Runtime::new(
        &harness.store,
        host,
        SessionId::new(ROOT).expect("a session id"),
        authority,
        start,
    )
}

#[test]
fn a_host_starts_out_having_reconciled_nothing() {
    let harness = Harness::new();
    let host = harness.host();
    let authority = AlwaysAuthorized;
    let start = harness.child_session_start();
    let runtime = runtime(&harness, &host, &authority, &start);

    assert_eq!(runtime.recovery_state(), RecoveryState::Pending);
}

#[test]
fn a_pass_that_reconciled_everything_leaves_the_host_with_nothing_left_to_do() {
    let harness = Harness::new();
    let host = harness.host();
    let authority = AlwaysAuthorized;
    let start = harness.child_session_start();
    let runtime = runtime(&harness, &host, &authority, &start);
    let resume = resume_options();
    let access = ResumeAccess {
        resume: &resume,
        images: &NoImages,
        wait: &start.wait,
    };
    let mut recovery = ScriptedRecovery::answering(vec![reconciled()]);

    let report =
        block_on(runtime.reconcile_after_restart(&mut recovery, &access, UnixMillis::new(1))).expect("a pass that ran");

    assert!(report.fully_reconciled());
    assert_eq!(runtime.recovery_state(), RecoveryState::Complete);
    assert_eq!(recovery.calls(), 1);
}

#[test]
fn a_host_that_reconciled_everything_does_not_walk_the_tree_again() {
    let harness = Harness::new();
    let host = harness.host();
    let authority = AlwaysAuthorized;
    let start = harness.child_session_start();
    let runtime = runtime(&harness, &host, &authority, &start);
    let resume = resume_options();
    let access = ResumeAccess {
        resume: &resume,
        images: &NoImages,
        wait: &start.wait,
    };
    let mut recovery = ScriptedRecovery::answering(vec![reconciled()]);

    block_on(runtime.reconcile_after_restart(&mut recovery, &access, UnixMillis::new(1))).expect("a pass that ran");
    let second = block_on(runtime.reconcile_after_restart(&mut recovery, &access, UnixMillis::new(2)))
        .expect("a pass that was not needed");

    assert_eq!(second, RecoveryReport::default());
    assert_eq!(recovery.calls(), 1);
    assert_eq!(runtime.recovery_state(), RecoveryState::Complete);
}

#[test]
fn a_pass_that_left_something_unreconciled_is_run_again_by_the_next_caller() {
    let harness = Harness::new();
    let host = harness.host();
    let authority = AlwaysAuthorized;
    let start = harness.child_session_start();
    let runtime = runtime(&harness, &host, &authority, &start);
    let resume = resume_options();
    let access = ResumeAccess {
        resume: &resume,
        images: &NoImages,
        wait: &start.wait,
    };
    let mut recovery = ScriptedRecovery::answering(vec![incomplete(), reconciled()]);

    let first =
        block_on(runtime.reconcile_after_restart(&mut recovery, &access, UnixMillis::new(1))).expect("a pass that ran");
    assert!(!first.fully_reconciled());
    assert_eq!(runtime.recovery_state(), RecoveryState::Deferred);

    block_on(runtime.reconcile_after_restart(&mut recovery, &access, UnixMillis::new(2))).expect("a second pass");

    assert_eq!(recovery.calls(), 2);
    assert_eq!(runtime.recovery_state(), RecoveryState::Complete);
}

#[test]
fn a_pass_that_could_not_run_leaves_the_host_willing_to_try_again() {
    let harness = Harness::new();
    let host = harness.host();
    let authority = AlwaysAuthorized;
    let start = harness.child_session_start();
    let runtime = runtime(&harness, &host, &authority, &start);
    let resume = resume_options();
    let access = ResumeAccess {
        resume: &resume,
        images: &NoImages,
        wait: &start.wait,
    };
    let mut recovery = ScriptedRecovery::answering(vec![Err(RecoveryError::SessionStoreUnavailable)]);

    let refused = block_on(runtime.reconcile_after_restart(&mut recovery, &access, UnixMillis::new(1)))
        .expect_err("a pass that could not run");

    assert_eq!(refused, RecoveryError::SessionStoreUnavailable);
    assert_eq!(runtime.recovery_state(), RecoveryState::Deferred);
}

#[test]
fn a_lazy_pass_that_could_not_run_is_swallowed_and_left_for_the_next_caller() {
    let harness = Harness::new();
    let host = harness.host();
    let authority = AlwaysAuthorized;
    let start = harness.child_session_start();
    let runtime = runtime(&harness, &host, &authority, &start);
    let resume = resume_options();
    let access = ResumeAccess {
        resume: &resume,
        images: &NoImages,
        wait: &start.wait,
    };
    let mut recovery = ScriptedRecovery::answering(vec![Err(RecoveryError::SessionStoreUnavailable), reconciled()]);

    block_on(runtime.recover_if_needed(&mut recovery, &access, UnixMillis::new(1)));
    assert_eq!(runtime.recovery_state(), RecoveryState::Deferred);

    block_on(runtime.recover_if_needed(&mut recovery, &access, UnixMillis::new(2)));
    assert_eq!(runtime.recovery_state(), RecoveryState::Complete);
    assert_eq!(recovery.calls(), 2);
}

#[test]
fn a_host_with_nothing_reconciled_admits_a_background_pass_without_running_it() {
    let harness = Harness::new();
    let host = harness.host();
    let authority = AlwaysAuthorized;
    let start = harness.child_session_start();
    let runtime = runtime(&harness, &host, &authority, &start);
    let resume = resume_options();
    let access = ResumeAccess {
        resume: &resume,
        images: &NoImages,
        wait: &start.wait,
    };
    let mut recovery = ScriptedRecovery::answering(vec![reconciled()]);

    let scheduled = runtime
        .request_background_recovery(UnixMillis::new(1))
        .expect("a pass to have been admitted");

    assert_eq!(runtime.recovery_state(), RecoveryState::Scheduled);
    assert_eq!(recovery.calls(), 0);

    block_on(runtime.background_recovery_main(scheduled, &mut recovery, &access));

    assert_eq!(runtime.recovery_state(), RecoveryState::Complete);
    assert_eq!(recovery.calls(), 1);
}

#[test]
fn a_host_that_reconciled_everything_admits_no_background_pass() {
    let harness = Harness::new();
    let host = harness.host();
    let authority = AlwaysAuthorized;
    let start = harness.child_session_start();
    let runtime = runtime(&harness, &host, &authority, &start);
    let resume = resume_options();
    let access = ResumeAccess {
        resume: &resume,
        images: &NoImages,
        wait: &start.wait,
    };
    let mut recovery = ScriptedRecovery::answering(vec![reconciled()]);
    block_on(runtime.reconcile_after_restart(&mut recovery, &access, UnixMillis::new(1))).expect("a pass that ran");

    assert!(runtime.request_background_recovery(UnixMillis::new(2)).is_none());
    assert_eq!(recovery.calls(), 1);
}

#[test]
fn a_pass_already_admitted_is_not_admitted_a_second_time() {
    let harness = Harness::new();
    let host = harness.host();
    let authority = AlwaysAuthorized;
    let start = harness.child_session_start();
    let runtime = runtime(&harness, &host, &authority, &start);

    let _scheduled = runtime
        .request_background_recovery(UnixMillis::new(1))
        .expect("a pass to have been admitted");

    assert!(runtime.request_background_recovery(UnixMillis::new(2)).is_none());
}

#[test]
fn an_explicit_caller_runs_a_pass_that_was_admitted_and_never_polled() {
    let harness = Harness::new();
    let host = harness.host();
    let authority = AlwaysAuthorized;
    let start = harness.child_session_start();
    let runtime = runtime(&harness, &host, &authority, &start);
    let resume = resume_options();
    let access = ResumeAccess {
        resume: &resume,
        images: &NoImages,
        wait: &start.wait,
    };
    let mut recovery = ScriptedRecovery::answering(vec![reconciled()]);
    let scheduled = runtime
        .request_background_recovery(UnixMillis::new(1))
        .expect("a pass to have been admitted");

    let report =
        block_on(runtime.reconcile_after_restart(&mut recovery, &access, UnixMillis::new(2))).expect("a pass that ran");

    assert!(report.fully_reconciled());
    assert_eq!(runtime.recovery_state(), RecoveryState::Complete);
    assert_eq!(recovery.calls(), 1);

    block_on(runtime.background_recovery_main(scheduled, &mut recovery, &access));

    assert_eq!(recovery.calls(), 1);
    assert_eq!(runtime.recovery_state(), RecoveryState::Complete);
}

#[test]
fn a_background_pass_that_could_not_run_leaves_the_host_willing_to_try_again() {
    let harness = Harness::new();
    let host = harness.host();
    let authority = AlwaysAuthorized;
    let start = harness.child_session_start();
    let runtime = runtime(&harness, &host, &authority, &start);
    let resume = resume_options();
    let access = ResumeAccess {
        resume: &resume,
        images: &NoImages,
        wait: &start.wait,
    };
    let mut recovery = ScriptedRecovery::answering(vec![Err(RecoveryError::SessionStoreUnavailable)]);
    let scheduled = runtime
        .request_background_recovery(UnixMillis::new(1))
        .expect("a pass to have been admitted");

    block_on(runtime.background_recovery_main(scheduled, &mut recovery, &access));

    assert_eq!(runtime.recovery_state(), RecoveryState::Deferred);
    assert!(runtime.request_background_recovery(UnixMillis::new(2)).is_none());
}

#[test]
fn a_background_pass_that_left_something_unreconciled_is_run_again_by_the_next_explicit_caller() {
    let harness = Harness::new();
    let host = harness.host();
    let authority = AlwaysAuthorized;
    let start = harness.child_session_start();
    let runtime = runtime(&harness, &host, &authority, &start);
    let resume = resume_options();
    let access = ResumeAccess {
        resume: &resume,
        images: &NoImages,
        wait: &start.wait,
    };
    let mut recovery = ScriptedRecovery::answering(vec![incomplete(), reconciled()]);
    let scheduled = runtime
        .request_background_recovery(UnixMillis::new(1))
        .expect("a pass to have been admitted");

    block_on(runtime.background_recovery_main(scheduled, &mut recovery, &access));

    assert_eq!(runtime.recovery_state(), RecoveryState::Deferred);

    let report =
        block_on(runtime.reconcile_after_restart(&mut recovery, &access, UnixMillis::new(2))).expect("a pass that ran");

    assert!(report.fully_reconciled());
    assert_eq!(runtime.recovery_state(), RecoveryState::Complete);
    assert_eq!(recovery.calls(), 2);
}

/// A pass that stays under way until the test lets it finish.
struct HeldRecovery {
    released: std::rc::Rc<std::cell::Cell<bool>>,
}

#[async_trait::async_trait(?Send)]
impl TreeRecovery for HeldRecovery {
    async fn recover_tree(
        &mut self,
        _access: &ResumeAccess<'_>,
        _host: &SessionHost<'_>,
        _root_id: &SessionId,
        _timestamp_ms: UnixMillis,
    ) -> Result<RecoveryReport, RecoveryError> {
        let released = self.released.clone();
        std::future::poll_fn(move |context| {
            if released.get() {
                std::task::Poll::Ready(())
            } else {
                context.waker().wake_by_ref();
                std::task::Poll::Pending
            }
        })
        .await;
        reconciled()
    }
}

#[derive(Default)]
struct CountingWaker(std::sync::atomic::AtomicUsize);

impl std::task::Wake for CountingWaker {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl CountingWaker {
    fn wakes(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[test]
fn a_second_caller_waits_for_the_pass_already_under_way_instead_of_walking_the_tree_again() {
    let harness = Harness::new();
    let host = harness.host();
    let authority = AlwaysAuthorized;
    let start = harness.child_session_start();
    let runtime = runtime(&harness, &host, &authority, &start);
    let resume = resume_options();
    let access = ResumeAccess {
        resume: &resume,
        images: &NoImages,
        wait: &start.wait,
    };
    let released = std::rc::Rc::new(std::cell::Cell::new(false));
    let mut held = HeldRecovery {
        released: released.clone(),
    };
    let mut second_recovery = ScriptedRecovery::answering(Vec::new());
    let parked = Arc::new(CountingWaker::default());
    let parked_waker = std::task::Waker::from(parked.clone());
    let mut parked_context = std::task::Context::from_waker(&parked_waker);
    let mut first_context = std::task::Context::from_waker(std::task::Waker::noop());

    let mut first = std::pin::pin!(runtime.reconcile_after_restart(&mut held, &access, UnixMillis::new(1)));
    let mut second = std::pin::pin!(runtime.reconcile_after_restart(&mut second_recovery, &access, UnixMillis::new(2)));

    assert!(first.as_mut().poll(&mut first_context).is_pending());
    assert_eq!(runtime.recovery_state(), RecoveryState::Running);
    assert!(second.as_mut().poll(&mut parked_context).is_pending());
    assert_eq!(parked.wakes(), 0);

    released.set(true);
    let std::task::Poll::Ready(first_report) = first.as_mut().poll(&mut first_context) else {
        panic!("a released pass finishes");
    };
    assert!(first_report.expect("a pass that ran").fully_reconciled());
    assert_eq!(parked.wakes(), 1);

    let std::task::Poll::Ready(second_report) = second.as_mut().poll(&mut parked_context) else {
        panic!("a woken caller finds the tree already in order");
    };
    assert_eq!(second_report.expect("nothing left to do"), RecoveryReport::default());
    assert_eq!(runtime.recovery_state(), RecoveryState::Complete);
}

#[test]
fn a_pass_abandoned_part_way_leaves_the_host_willing_to_try_again_and_wakes_its_waiters() {
    let harness = Harness::new();
    let host = harness.host();
    let authority = AlwaysAuthorized;
    let start = harness.child_session_start();
    let runtime = runtime(&harness, &host, &authority, &start);
    let resume = resume_options();
    let access = ResumeAccess {
        resume: &resume,
        images: &NoImages,
        wait: &start.wait,
    };
    let mut held = HeldRecovery {
        released: std::rc::Rc::new(std::cell::Cell::new(false)),
    };
    let mut retry = ScriptedRecovery::answering(vec![reconciled()]);
    let parked = Arc::new(CountingWaker::default());
    let parked_waker = std::task::Waker::from(parked.clone());
    let mut parked_context = std::task::Context::from_waker(&parked_waker);
    let mut first_context = std::task::Context::from_waker(std::task::Waker::noop());

    {
        let mut first = Box::pin(runtime.reconcile_after_restart(&mut held, &access, UnixMillis::new(1)));
        assert!(first.as_mut().poll(&mut first_context).is_pending());
        let mut second = std::pin::pin!(runtime.reconcile_after_restart(&mut retry, &access, UnixMillis::new(2)));
        assert!(second.as_mut().poll(&mut parked_context).is_pending());

        drop(first);
        assert_eq!(runtime.recovery_state(), RecoveryState::Deferred);
        assert_eq!(parked.wakes(), 1);

        let std::task::Poll::Ready(report) = second.as_mut().poll(&mut parked_context) else {
            panic!("the woken caller runs the pass the abandoned one never finished");
        };
        assert!(report.expect("a pass that ran").fully_reconciled());
    }
    assert_eq!(retry.calls(), 1);
    assert_eq!(runtime.recovery_state(), RecoveryState::Complete);
}
