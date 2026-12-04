//! What an owner has to borrow before one can be built at all.
//!
//! `Owner` borrows its session store, its manager and its services, and the
//! manager borrows the store in turn, so no helper can hand back a built owner
//! without also handing back what it borrows from. This module holds the
//! borrowed half so each test can own it for as long as its owner lives.
//!
//! It exists as a module rather than as a fixture inside one test module
//! because three slices of `Owner` are being landed by three agents into three
//! files, and a double written three times is three chances for the seams to
//! disagree about what a bare owner is.

use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, Mode as FileMode};

use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::{DurableSessionPreferences, INDEX_FILE, SessionIndex, WorkspaceRoot};
use trogonai_harness_subagent::AdmissionSnapshot;
use trogonai_harness_subagent::QueuedMessage;
use trogonai_harness_subagent::communication_manager::{Error as NotificationError, PollOutcome};
use trogonai_harness_subagent::execution::capture::CaptureRequest;
use trogonai_harness_subagent::execution::notification::NotificationPoller;
use trogonai_harness_subagent::execution::recovery::RunOutcome;
use trogonai_harness_subagent::execution::services::ServiceError;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ModelId, Profile};

use std::path::Path;
use std::time::Duration;

use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{Clock, Entropy, Timer};
use trogonai_harness_images::SnapshotUnavailableError;
use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::log::Options;
use trogonai_harness_session::resume::LegacyImageRepair;
use trogonai_harness_session::start::start_writable_session;
use trogonai_harness_session::store_types::ResumeOptions;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_subagent::command::{Command, CommandInput, CreateInput, MessageInput, MessageSendInput};
use trogonai_harness_subagent::control_store;
use trogonai_harness_subagent::lifecycle::Mode;
use trogonai_harness_subagent::manager::{Context, Manager};
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::time::UnixMillis;

use crate::subagent_execution::services::Services;
use crate::subagent_execution::tool_host_runtime::ChildRunner;
use crate::subagent_execution::turn_context::TurnContext;

use super::ResumeAccess;

/// Settings that answer every workspace the same way.
#[derive(Debug)]
pub struct Settings;

#[async_trait::async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("model-from-settings").expect("a model name"),
            effort: ReasoningEffort::Auto,
            fast_mode: false,
        }
    }
}

/// A services seam that refuses everything asked of it.
///
/// Refusing is a stronger double than answering for any owner method that is
/// supposed to reach nothing: if one of them ever starts running a child, the
/// test fails instead of passing quietly on a canned reply.
pub struct RefusingServices;

#[async_trait::async_trait(?Send)]
impl ChildRunner for RefusingServices {
    async fn run(
        &self,
        _turn: &mut TurnContext<'_>,
        _message: QueuedMessage,
        _admission: AdmissionSnapshot,
        _cancel: &CancelToken,
        _communication: &mut Option<Box<dyn trogonai_harness_subagent::scheduler_persistence::LedgerScope>>,
    ) -> Result<RunOutcome, ServiceError> {
        Err(ServiceError::ProviderFailed)
    }
}

#[async_trait::async_trait(?Send)]
impl Services for RefusingServices {
    async fn capture(&self, _request: CaptureRequest) -> Result<AdmissionSnapshot, ServiceError> {
        Err(ServiceError::ProviderFailed)
    }
}

/// What an owner borrows, kept alive for as long as the owner is.
pub struct Borrowed {
    /// The sessions the owner supervises children in.
    pub store: SessionStore,
    /// The seam every turn would run through, which refuses to run any.
    pub services: RefusingServices,
    /// The same directory the store writes those sessions into.
    ///
    /// Kept beside the store because a test that has to act on a child the way
    /// another process would has no way in through the store: what the store
    /// holds is a `PrivateDirHandle`, and holding a lock is not on that trait.
    /// `MemoryPrivateDir::dir` reaches the child from here.
    pub sessions_dir: Arc<MemoryPrivateDir>,
}

impl Borrowed {
    /// A store with no sessions in it and a services seam that refuses.
    #[must_use]
    pub fn new() -> Self {
        let (store, sessions_dir) = block_on(empty_store());
        Self {
            store,
            services: RefusingServices,
            sessions_dir,
        }
    }
}

/// A session store over a fresh private home with an empty index, and the
/// directory it keeps sessions in.
async fn empty_store() -> (SessionStore, Arc<MemoryPrivateDir>) {
    let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    let sessions = home
        .put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
    sessions.put_file(
        INDEX_FILE,
        SessionIndex::new(Vec::new()).encode().into_bytes(),
        FileMode::PRIVATE_FILE,
    );
    let root = SessionsRoot::from_home(home.as_ref(), "/home/ada", OpenMode::Writable)
        .await
        .expect("a root under a fresh home");
    (
        SessionStore::new(
            root,
            WorkspaceRoot::new("/projects/trogonai").expect("an absolute root"),
            Arc::new(Settings),
        ),
        sessions,
    )
}

/// Entropy that answers the same bytes every time.
pub struct SameEntropy;

impl Entropy for SameEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(7);
    }
}

/// What a `SessionHost` has to borrow, kept alive for as long as one is.
///
/// [`Borrowed`] is what an owner borrows; this is what a call into one
/// borrows. They are separate because an owner can be built without a host
/// and most owner methods never take one, so a test that reaches no host
/// should not have to stand one up.
pub struct Host {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: SameEntropy,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Host {
    /// A host over a clock that does not move and a tracer that says nothing.
    #[must_use]
    pub fn new() -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            clock: Arc::new(clock),
            timer: Arc::new(timer),
            entropy: SameEntropy,
            cancel: CancelToken::new(),
            tracer: Arc::new(Tracer::disabled()),
        }
    }

    /// The borrowed view a session call takes.
    #[must_use]
    pub fn as_host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }
}

/// A repair that refuses every image, for a resume where images are not what
/// is being measured.
pub struct NoImages;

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

/// What a `ResumeAccess` has to borrow, kept alive for as long as one is.
pub struct Resume {
    options: ResumeOptions,
    images: NoImages,
    wait: HeldCommitWait,
}

impl Resume {
    /// A resume access over defaults, an image repair that refuses
    /// everything, and a wait against the same clock and timer the paired
    /// host uses.
    #[must_use]
    pub fn new(held: &Host) -> Self {
        Self {
            options: ResumeOptions::default(),
            images: NoImages,
            wait: HeldCommitWait {
                within: Duration::from_millis(2_000),
                clock: Arc::clone(&held.clock),
                timer: Arc::clone(&held.timer),
                cancel: held.cancel.clone(),
            },
        }
    }

    /// The borrowed view a resume call takes.
    #[must_use]
    pub fn as_access(&self) -> ResumeAccess<'_> {
        ResumeAccess {
            resume: &self.options,
            images: &self.images,
            wait: &self.wait,
        }
    }
}

/// A session id from a name, for the children a test names.
#[must_use]
pub fn child(id: &str) -> SessionId {
    SessionId::new(id).expect("a non-empty session id")
}

/// One fixed instant, so a test asserting a timestamp asserts a constant.
#[must_use]
pub fn now() -> UnixMillis {
    UnixMillis::new(1_700_000_000_000)
}

/// Starts a real session per name over the store an owner already borrows.
///
/// `Borrowed` hands back an empty store, which is all any owner method that
/// reaches nothing needs. The durable half reaches the control store, so it
/// needs sessions that exist: a child with no session of its own refuses at
/// the open, which never exercises the lock, the load or the save.
///
/// Names are session ids rather than an opaque handle because every caller
/// already has the name and wants to assert against it afterwards.
pub fn seed(borrowed: &Borrowed, held: &Host, names: &[&str]) {
    for name in names {
        let started = block_on(start_writable_session(
            &borrowed.store,
            DurableSessionState::new(
                child(name),
                WorkspaceRoot::new("/projects/trogonai").expect("an absolute root"),
                UnixMillis::new(1),
                DurableSessionPreferences {
                    provider: None,
                    service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
                    model: ModelId::new("rust/test1").expect("a model name"),
                    effort: ReasoningEffort::Auto,
                    fast_mode: false,
                },
            ),
            &Options::default(),
            HeldCommitWait {
                within: Duration::from_millis(2_000),
                clock: Arc::clone(&held.clock),
                timer: Arc::clone(&held.timer),
                cancel: held.cancel.clone(),
            },
            &held.as_host(),
        ))
        .expect("a fresh session");
        drop(started);
    }
}

/// The context a command arrives in, from the actor and the operation.
#[must_use]
pub fn calling(actor: &str, operation: &str) -> Context {
    let mut context = Context::new(child(actor), now());
    context.operation_id = Some(OperationId::new(operation).expect("an operation id"));
    context
}

/// Gives the child a control record by creating it the way the manager does.
///
/// A record built as a literal would be a guess at what a create writes.
/// This one is whatever a create actually writes, so a test over it stays
/// true when the record's shape moves.
pub fn adopt(manager: &Manager<'_>, held: &Host, parent: &str, name: &str) {
    let mut creating = calling(parent, "op-create");
    creating.created_child_id = Some(child(name));
    block_on(
        manager.execute(
            &held.as_host(),
            &Command::validated(CommandInput {
                create: Some(CreateInput {
                    name: Some(name.to_owned()),
                    mode: Some(Mode::Persistent),
                    ..CreateInput::default()
                }),
                ..CommandInput::default()
            })
            .expect("a create command"),
            &creating,
        ),
    )
    .expect("a child that was started");
}

/// Queues one turn on a child that already exists.
pub fn queue(manager: &Manager<'_>, held: &Host, parent: &str, name: &str) {
    block_on(
        manager.execute(
            &held.as_host(),
            &Command::validated(CommandInput {
                message: Some(MessageInput {
                    send: Some(MessageSendInput {
                        id: name.to_owned(),
                        content: "keep going".to_owned(),
                    }),
                    milestone: None,
                }),
                ..CommandInput::default()
            })
            .expect("a send command"),
            &calling(parent, "op-send"),
        ),
    )
    .expect("a turn that was queued");
}

/// The id of the one turn [`queue`] put on a child.
#[must_use]
pub fn queued_work_id(borrowed: &Borrowed, name: &str) -> OperationId {
    let mut capability = block_on(borrowed.store.open_subagent_control_writable(&child(name)))
        .expect("a writable hold on the child branch");
    let mut store = control_store::Store::new(&mut capability, child(name));
    let record = block_on(store.load()).expect("a record a create wrote");
    record.queue.first().expect("the turn that was queued").id.clone()
}

/// A poller that says every unit of work it is asked about has stopped.
///
/// An owner registers reporting schedules only while a poller is installed
/// ([`Owner::register_notification_schedule`] no-ops on `None`), so a test about what happens
/// to a schedule needs one before it can have a schedule at all.
///
/// It records what it was asked, so a test can tell "the schedule was polled
/// and said to stop" apart from "there was no schedule to poll", which are the
/// two outcomes a removed and a woken schedule produce.
#[derive(Default)]
pub struct StoppedPoller {
    polled: std::cell::RefCell<Vec<(SessionId, OperationId)>>,
}

impl StoppedPoller {
    /// Every unit of work this poller was asked about, in the order asked.
    #[must_use]
    pub fn polled(&self) -> Vec<(SessionId, OperationId)> {
        self.polled.borrow().clone()
    }
}

#[async_trait::async_trait(?Send)]
impl NotificationPoller for StoppedPoller {
    async fn poll(
        &self,
        child_id: &SessionId,
        work_id: &OperationId,
        _now_ms: UnixMillis,
    ) -> Result<PollOutcome, NotificationError> {
        self.polled.borrow_mut().push((child_id.clone(), work_id.clone()));
        Ok(PollOutcome::Stopped)
    }
}
