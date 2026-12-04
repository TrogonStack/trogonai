use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::clock::Clock;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Entropy, Mode as FileMode, Timer};
use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_session::log::Options as LogOptions;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::start::start_writable_session;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::{DurableSessionPreferences, WorkspaceRoot};
use trogonai_harness_subagent::authority::{HostAuthority, HostResolveError};
use trogonai_harness_subagent::command::{CreateCommand, CreateInput, InspectCommand, InspectInput, InspectSection};
use trogonai_harness_subagent::lifecycle::Mode;
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_types::config::{ConversationLanguage, ReasoningEffort};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ModelId, Profile};

use super::*;
use trogonai_harness_subagent::create_store::persistence::ReservationScope;

const HOME: &str = "/home/ada";
const PROJECT: &str = "/projects/trogonai";
const ROOT: &str = "root-session";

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

struct NoHostAuthority;

impl HostResolver for NoHostAuthority {
    fn resolve(&self, _root_id: &SessionId) -> Result<HostAuthority, HostResolveError> {
        Err(HostResolveError::Unavailable)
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

struct Harness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: NoEntropy,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Harness {
    fn new() -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            clock: Arc::new(clock),
            timer: Arc::new(timer),
            entropy: NoEntropy,
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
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

    fn child_session_start(&self) -> ChildSessionStart {
        ChildSessionStart {
            options: LogOptions::default(),
            wait: HeldCommitWait {
                within: Duration::from_millis(2000),
                clock: Arc::clone(&self.clock),
                timer: Arc::clone(&self.timer),
                cancel: self.cancel.clone(),
            },
        }
    }
}

fn store_holding(names: &[&str], harness: &Harness) -> SessionStore {
    let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    home.put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
    let root =
        block_on(SessionsRoot::from_home(home.as_ref(), HOME, OpenMode::Writable)).expect("a root under a fresh home");
    let store = SessionStore::new(
        root,
        WorkspaceRoot::new(PROJECT).expect("an absolute root"),
        Arc::new(Settings),
    );
    for name in names {
        let started = block_on(start_writable_session(
            &store,
            DurableSessionState::new(
                SessionId::new(*name).expect("a session id"),
                WorkspaceRoot::new(PROJECT).expect("an absolute root"),
                UnixMillis::new(1),
                preferences(),
            ),
            &LogOptions::default(),
            harness.child_session_start().wait,
            &harness.host(),
        ))
        .expect("a fresh session");
        drop(started);
    }
    store
}

fn root_id() -> SessionId {
    SessionId::new(ROOT).expect("a session id")
}

fn defaults() -> Defaults {
    Defaults {
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        provider: trogonai_harness_types::ProviderId::Gateway,
        model: ModelId::new("session/default").expect("a model name"),
        effort: ReasoningEffort::Auto,
        fast_mode: false,
        conversation_language: ConversationLanguage::default(),
    }
}

fn context_under(call: &str) -> Context {
    let mut context = Context::new(root_id(), UnixMillis::new(100));
    context.operation_id = Some(OperationId::new(call).expect("an operation name"));
    context
}

fn create_asking(permission_mode: Option<PermissionMode>) -> CreateCommand {
    CreateCommand::validated(CreateInput {
        name: Some("scout".to_owned()),
        mode: Some(Mode::OneOff),
        prompt: Some("do the thing".to_owned()),
        permission_mode,
        ..CreateInput::default()
    })
    .expect("a create trogonai just built")
}

#[test]
fn injected_startup_forwards_create_and_replay_without_starting_twice() {
    struct Forward<'a> {
        native: NativeChildStartup<'a>,
        calls: &'a Cell<usize>,
        already_exists: bool,
    }
    #[async_trait::async_trait(?Send)]
    impl ChildStartup for Forward<'_> {
        async fn start(
            &self,
            id: SessionId,
            create: &CreateCommand,
            defaults: &Defaults,
            timestamp: UnixMillis,
            host: &SessionHost<'_>,
            workspace_root: Option<WorkspaceRoot>,
        ) -> Result<ChildStartupOutcome<'_>, StartError> {
            self.calls.set(self.calls.get() + 1);
            assert_eq!(workspace_root, None, "a shared child starts in its parent's root");
            assert_eq!(create.prompt.as_deref(), Some("do the thing"));
            assert_eq!(defaults.model, preferences().model);
            assert_eq!(timestamp, UnixMillis::new(100));
            let outcome = self.native.start(id, create, defaults, timestamp, host, None).await?;
            if self.already_exists {
                let ChildStartupOutcome::Created(resource) = outcome else {
                    panic!("fresh child")
                };
                resource.park();
                Ok(ChildStartupOutcome::AlreadyExists)
            } else {
                Ok(outcome)
            }
        }
    }
    for already_exists in [false, true] {
        let harness = Harness::new();
        let sessions = store_holding(&[ROOT], &harness);
        let host = harness.host();
        let start = harness.child_session_start();
        let calls = Cell::new(0);
        let runtime =
            Runtime::new(&sessions, &host, root_id(), &NoHostAuthority, &start).with_child_startup(Box::new(Forward {
                native: NativeChildStartup::new(&sessions, &start),
                calls: &calls,
                already_exists,
            }));
        let mut first = context_under("startup-forward");
        block_on(runtime.create_child(create_asking(None), &mut first, &defaults())).expect("create");
        let mut replay = context_under("startup-forward");
        block_on(runtime.create_child(create_asking(None), &mut replay, &defaults())).expect("replay");
        assert_eq!(first.created_child_id, replay.created_child_id);
        assert_eq!(calls.get(), 1);
    }
}

#[test]
fn native_startup_discards_pristine_failure_and_preserves_indeterminate() {
    for (code, retained) in [
        (FailureCode::StoreFailure, false),
        (FailureCode::ControlCommitIndeterminate, true),
    ] {
        let harness = Harness::new();
        let sessions = store_holding(&[ROOT], &harness);
        let host = harness.host();
        let start = harness.child_session_start();
        let native = NativeChildStartup::new(&sessions, &start);
        let id = SessionId::new("startup-child").expect("id");
        let ChildStartupOutcome::Created(resource) = block_on(native.start(
            id.clone(),
            &create_asking(None),
            &defaults(),
            UnixMillis::new(100),
            &host,
            None,
        ))
        .expect("start") else {
            panic!("fresh")
        };
        block_on(complete_child_startup(resource, &Err(Failure::execute(code)), &host));
        let outcome = block_on(native.start(id, &create_asking(None), &defaults(), UnixMillis::new(100), &host, None))
            .expect("retry");
        assert_eq!(matches!(outcome, ChildStartupOutcome::AlreadyExists), retained);
        if let ChildStartupOutcome::Created(resource) = outcome {
            block_on(resource.discard_determinate(&host));
        }
    }
}

#[test]
fn a_create_that_named_no_mode_is_given_the_one_its_parent_may_pass_down() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, root_id(), &NoHostAuthority, &start);

    let mut command = Command::Create(create_asking(None));
    let admitted = block_on(runtime.admit_model_command(&mut command, &root_id(), PermissionMode::Ask))
        .expect("the root's own mode needs no resolving");

    assert!(admitted);
    let Command::Create(create) = &command else {
        panic!("the command it was given back is still a create");
    };
    assert_eq!(create.configuration.permission_mode, PermissionMode::Ask);
}

#[test]
fn a_create_asking_for_more_than_its_parent_holds_is_refused() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, root_id(), &NoHostAuthority, &start);

    let mut command = Command::Create(create_asking(Some(PermissionMode::Yolo)));
    let admitted = block_on(runtime.admit_model_command(&mut command, &root_id(), PermissionMode::Ask))
        .expect("the root's own mode needs no resolving");

    assert!(!admitted);
}

#[test]
fn a_command_that_is_not_about_permission_is_admitted_without_resolving_anything() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, root_id(), &NoHostAuthority, &start);

    let mut command = Command::Inspect(
        InspectCommand::validated(InspectInput {
            id: Some(ROOT.to_owned()),
            sections: vec![InspectSection::Status],
            ..InspectInput::default()
        })
        .expect("an inspect trogonai just built"),
    );
    let admitted = block_on(runtime.admit_model_command(
        &mut command,
        &SessionId::new("child-session").expect("a session id"),
        PermissionMode::Ask,
    ))
    .expect("an inspect never reaches the resolver");

    assert!(admitted);
}

#[test]
fn a_create_with_no_operation_name_is_refused_only_after_the_record_is_read() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, root_id(), &NoHostAuthority, &start);

    let mut context = Context::new(root_id(), UnixMillis::new(100));
    let refused = block_on(runtime.create_child(create_asking(None), &mut context, &defaults()))
        .expect_err("a create with no operation name cannot be replayed");

    assert_eq!(refused.code, FailureCode::OperationIdRequired);
}

#[test]
fn the_record_is_opened_before_the_operation_name_is_asked_for() {
    let harness = Harness::new();
    let sessions = store_holding(&[], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, root_id(), &NoHostAuthority, &start);

    let mut context = Context::new(root_id(), UnixMillis::new(100));
    let refused = block_on(runtime.create_child(create_asking(None), &mut context, &defaults()))
        .expect_err("a root the store does not hold has no record to open");

    assert_eq!(
        refused.code,
        FailureCode::SessionNotFound,
        "a missing session record is reported before operation-name validation"
    );
}

#[test]
fn a_second_call_under_one_operation_name_hands_back_the_child_the_first_reserved() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, root_id(), &NoHostAuthority, &start);

    let mut first = context_under("call-create");
    block_on(runtime.create_child(create_asking(None), &mut first, &defaults()))
        .expect("a child the store could start");
    let mut second = context_under("call-create");
    block_on(runtime.create_child(create_asking(None), &mut second, &defaults()))
        .expect("the same call answered again");

    assert_eq!(first.created_child_id, second.created_child_id);
    assert!(first.created_child_id.is_some());
}

#[test]
fn create_child_does_not_contend_with_itself_when_the_minted_child_id_is_its_own_root() {
    // Entropy is fixed in this harness, so the id `generate_session_id`
    // mints for a fresh child never depends on which session is asking
    // for one. Naming the root with the exact id that minting will
    // produce next reproduces, deterministically and without any real
    // wall-clock wait, the one case where `create_child`'s reservation
    // lock (taken on the root) and `mutate_create`'s control lock (taken
    // on the freshly minted child) name the identical session and so the
    // identical physical lock file.
    let harness = Harness::new();
    let host = harness.host();
    let colliding_id = generate_session_id(host.clock.as_ref(), host.entropy);
    let sessions = store_holding(&[colliding_id.as_str()], &harness);
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, colliding_id.clone(), &NoHostAuthority, &start);

    let mut context = Context::new(colliding_id, UnixMillis::new(100));
    context.operation_id = Some(OperationId::new("collide").expect("an operation name"));

    let result = block_on(runtime.create_child(create_asking(None), &mut context, &defaults()));

    // A session minting itself as its own child is a self-parent cycle,
    // which the manager is right to refuse once it gets far enough to
    // ask. What must not happen is that create_child never gets that
    // far because it is still holding its own reservation lock when
    // mutate_create asks for the identically named control lock on the
    // same session: that self-contention can only time out, and it
    // times out as `ControlLockBusy` rather than reaching the cycle
    // check at all.
    if let Err(failure) = result {
        assert_ne!(
            failure.code,
            FailureCode::ControlLockBusy,
            "create_child contended with itself for the control lock instead of reaching \
                 the manager's own decision about the create",
        );
        assert_eq!(
            failure.code,
            FailureCode::RelationshipCycle,
            "a session minting itself as its own child should be refused as a cycle, not \
                 fail for some other reason"
        );
    }
}

#[test]
fn injected_reservations_forward_create_replay_and_conflict_to_the_native_store() {
    struct Forward<'a> {
        sessions: &'a SessionStore,
        opens: &'a Cell<usize>,
    }

    #[async_trait::async_trait(?Send)]
    impl ReservationPersistence for Forward<'_> {
        async fn open(&self, root: &SessionId) -> Result<Box<dyn ReservationScope + '_>, SubagentControlError> {
            self.opens.set(self.opens.get() + 1);
            Ok(Box::new(
                NativeReservationPersistence::new(self.sessions).open(root).await?,
            ))
        }
    }

    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let opens = Cell::new(0);
    let runtime =
        Runtime::new(&sessions, &host, root_id(), &NoHostAuthority, &start).with_reservations(Box::new(Forward {
            sessions: &sessions,
            opens: &opens,
        }));
    let mut first = context_under("forward-create");
    block_on(runtime.create_child(create_asking(None), &mut first, &defaults())).expect("forwarded create");
    let mut replay = context_under("forward-create");
    block_on(runtime.create_child(create_asking(None), &mut replay, &defaults())).expect("forwarded replay");
    assert_eq!(first.created_child_id, replay.created_child_id);
    let mut different = create_asking(None);
    different.prompt = Some("different request".to_owned());
    let failure = block_on(runtime.create_child(different, &mut context_under("forward-create"), &defaults()))
        .expect_err("conflicting request");
    assert_eq!(failure.code, FailureCode::OperationConflict);
    assert_eq!(opens.get(), 3);
}

#[test]
fn one_operation_name_carrying_a_different_request_is_refused_as_a_conflict() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, root_id(), &NoHostAuthority, &start);

    block_on(runtime.create_child(create_asking(None), &mut context_under("call-create"), &defaults()))
        .expect("a child the store could start");

    let mut different = create_asking(None);
    different.prompt = Some("do something else".to_owned());
    let refused = block_on(runtime.create_child(different, &mut context_under("call-create"), &defaults()))
        .expect_err("one name cannot stand for two different requests");

    assert_eq!(refused.code, FailureCode::OperationConflict);
}
