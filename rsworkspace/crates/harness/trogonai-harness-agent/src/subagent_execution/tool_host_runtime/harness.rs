//! What a tool-host test needs before it can say anything about the host.
//!
//! A [`Runtime`] is a per-call view over borrowed collaborators, so every test
//! of one has to stand a real session store, a real host and a real clock up
//! first. That preamble is the same in every file in this module and says
//! nothing about the behavior under test, which is why it lives here rather
//! than three times over.
//!
//! [`Runtime`]: super::runtime::Runtime

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::CancelToken as Cancel;
use trogonai_harness_host::clock::Clock;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Entropy, Mode as FileMode, Timer, TraceSink};
use trogonai_harness_images::SnapshotUnavailableError;

use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::loaded_writable::LoadedWritableSession;
use trogonai_harness_session::log::Options as LogOptions;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::resume::LegacyImageRepair;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::start::{attach_loaded_writable_child_capability, start_writable_session};
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::store_types::ResumeOptions;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::{DurableSessionPreferences, WorkspaceRoot};
use trogonai_harness_subagent::AdmissionSnapshot;
use trogonai_harness_subagent::QueuedMessage;
use trogonai_harness_subagent::authority::{HostAuthority, HostResolveError, HostResolver};
use trogonai_harness_subagent::command::{CreateCommand, CreateInput};
use trogonai_harness_subagent::execution::capture::CaptureRequest;
use trogonai_harness_subagent::execution::recovery::RunOutcome;
use trogonai_harness_subagent::execution::services::ServiceError;
use trogonai_harness_subagent::lifecycle::Mode;
use trogonai_harness_subagent::tool_host::options::Defaults;
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::config::{ConversationLanguage, ReasoningEffort};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ModelId, Profile, SessionId};

use crate::subagent_execution::owner::ResumeAccess;
use crate::subagent_execution::services::Services;
use crate::subagent_execution::tool_host_runtime::ChildRunner;
use crate::subagent_execution::tool_host_runtime::runtime::ChildSessionStart;
use crate::subagent_execution::turn_context::TurnContext;

pub use crate::subagent_execution::tool_host_runtime::constants::{HOME, PROJECT};
use trogonai_harness_subagent::tool_host::authority::{
    CapabilityPolicy, HostCapabilities, ModePolicy, capture_host_authority,
};
use trogonai_harness_tools::subagent::SubagentTool;
use trogonai_harness_tools::{FileInfoTool, MemoryTool, ReadToolResultTool, SemanticSearchTool, ShellTool};

/// Entropy that is the same every time, so an id a test reads back is the id
/// the test can be written against.
pub struct NoEntropy;

impl Entropy for NoEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(7);
    }
}

/// Migration settings that hand back one fixed set of preferences.
#[derive(Debug)]
pub struct Settings;

#[async_trait::async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _workspace_root: &WorkspaceRoot) -> DurableSessionPreferences {
        preferences()
    }
}

/// A resolver that refuses every root, for the tests where host authority is
/// not what is being measured.
pub struct NoHostAuthority;

impl HostResolver for NoHostAuthority {
    fn resolve(&self, _root_id: &SessionId) -> Result<HostAuthority, HostResolveError> {
        Err(HostResolveError::Unavailable)
    }
}

/// Shipped tools of every risk, registered the way a host registers them.
///
/// `read_file` and `grep_files` are what plan mode admits; `write_file`,
/// `shell` and `memory` change things; `file_info`, `semantic_search` and
/// `read_tool_result` change nothing but are not among what reading was
/// promised; and `subagent` is the delegation tool no child inherits whatever
/// its risk. The file tools are the real components, so this needs
/// `mise run harness:components`.
#[must_use]
pub fn shipped_tools_of_every_risk() -> trogonai_harness_tooling::Registry {
    let mut registry = trogonai_harness_tooling::Registry::new();
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "the registry holds tools as Arc and these tests never leave their thread"
    )]
    let tools: [Arc<dyn trogonai_harness_contracts::Tool>; 6] = [
        Arc::new(ShellTool::new()),
        Arc::new(MemoryTool::new()),
        Arc::new(FileInfoTool::new()),
        Arc::new(SemanticSearchTool::new()),
        Arc::new(ReadToolResultTool::new()),
        Arc::new(SubagentTool::new()),
    ];
    for tool in tools {
        registry
            .register(tool)
            .expect("no two shipped tools answer to the same name");
    }
    let files = trogonai_harness_host::memory::MemoryFileSystem::new();
    assert!(
        trogonai_harness_tool_roles::test_components::register_file_tools(
            &mut registry,
            &["read_file", "grep_files", "write_file"],
            Path::new(PROJECT),
            Arc::new(files.clone()),
            Arc::new(files),
        ),
        "the file tools are components; run mise run harness:components"
    );
    registry
}

/// The names of the tools `admission` offers a turn over `registry`, sorted
/// so the order they were registered in does not matter.
#[must_use]
pub fn offered_names(admission: &AdmissionSnapshot, registry: &trogonai_harness_tooling::Registry) -> Vec<String> {
    let mut offered: Vec<String> = crate::subagent_adapter::offered_tool_specs(admission, registry)
        .into_iter()
        .map(|spec| spec.name.as_str().to_owned())
        .collect();
    offered.sort();
    offered
}

/// A host answering with what [`capture_host_authority`] captured over a
/// registry, which is how every shipping host answers.
///
/// [`capture_host_authority`]: trogonai_harness_subagent::tool_host::authority::capture_host_authority
pub struct CapturedHost(pub HostAuthority);

impl CapturedHost {
    /// What a host holding `registry` captures under `rules`, with
    /// `integrations` as its MCP tools.
    ///
    /// The session is in the shipped default mode, which narrows nothing, and
    /// its read-only mode admits the shipped read-only set, as on a native
    /// host.
    #[must_use]
    pub fn over(
        registry: &trogonai_harness_tooling::Registry,
        rules: trogonai_harness_permissions::PermissionRuleSet,
        integrations: Vec<trogonai_harness_types::ToolName>,
    ) -> Self {
        let modes = trogonai_harness_tooling::builtin_mode_set(trogonai_harness_tools::read_only_tools());
        let default = trogonai_harness_tooling::default_mode_id();
        Self(capture_host_authority(
            CapabilityPolicy {
                tools: registry,
                mode: ModePolicy::Active {
                    modes: &modes,
                    id: &default,
                },
            },
            HostCapabilities {
                integrations,
                rules,
                grants: trogonai_harness_permissions::SessionGrants::new(),
                permission_state: trogonai_harness_permissions::SessionPermissions::new(),
                mcp_view: None,
            },
        ))
    }
}

impl HostResolver for CapturedHost {
    fn resolve(&self, _root_id: &SessionId) -> Result<HostAuthority, HostResolveError> {
        Ok(self.0.clone())
    }
}

/// The preferences every harnessed session starts with.
#[must_use]
pub fn preferences() -> DurableSessionPreferences {
    DurableSessionPreferences {
        provider: None,
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        model: ModelId::new("session/default").expect("a model name"),
        effort: ReasoningEffort::Auto,
        fast_mode: false,
    }
}

/// A session id a test named itself.
#[must_use]
pub fn session(name: &str) -> SessionId {
    SessionId::new(name).expect("a session id")
}

/// The platform a harnessed host is built over, kept alive for as long as the
/// borrows it hands out.
pub struct Harness {
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    entropy: NoEntropy,
    cancel: CancelToken,
    tracer: Arc<Tracer>,
}

impl Default for Harness {
    fn default() -> Self {
        Self::new()
    }
}

impl Harness {
    /// A harness over a clock that does not move on its own, tracing nowhere.
    #[must_use]
    pub fn new() -> Self {
        Self::traced(Arc::new(Tracer::disabled()))
    }

    /// The same harness, with every trace line it writes kept in `sink`.
    #[must_use]
    pub fn recording(sink: &Arc<RecordingSink>) -> Self {
        let clock: Arc<dyn Clock> = Arc::new(FixedClock::new());
        let tracer = Tracer::new(Arc::clone(&clock)).with_sink(Arc::clone(sink) as Arc<dyn TraceSink>);
        Self::traced(Arc::new(tracer))
    }

    fn traced(tracer: Arc<Tracer>) -> Self {
        let clock = FixedClock::new();
        let timer = FixedTimer::on(clock.clone());
        Self {
            clock: Arc::new(clock),
            timer: Arc::new(timer),
            entropy: NoEntropy,
            cancel: CancelToken::new(),
            tracer,
        }
    }

    /// What a write through this harness is stamped and timed against.
    #[must_use]
    pub fn host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: &self.entropy,
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }

    /// [`Self::host`], minting ids from `entropy`, for a test whose children
    /// each need an id of their own where the harness's fixed entropy mints one.
    #[must_use]
    pub fn host_minting<'a>(&'a self, entropy: &'a dyn Entropy) -> SessionHost<'a> {
        SessionHost { entropy, ..self.host() }
    }

    /// How a child session opened through this harness is started.
    #[must_use]
    pub fn child_session_start(&self) -> ChildSessionStart {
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

/// A store with one started session per name in `names`.
#[must_use]
pub fn store_holding(names: &[&str], harness: &Harness) -> SessionStore {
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
                session(name),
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

/// A repair that refuses every image, for the tests where images are not what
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

/// A services seam that refuses everything asked of it.
///
/// Refusing is the stronger double for any method that is supposed to reach
/// nothing: a method that starts running a child fails the test instead of
/// passing quietly on a canned reply.
pub struct RefusingServices;

#[async_trait::async_trait(?Send)]
impl ChildRunner for RefusingServices {
    async fn run(
        &self,
        _turn: &mut TurnContext<'_>,
        _message: QueuedMessage,
        _admission: AdmissionSnapshot,
        _cancel: &Cancel,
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

/// Every trace line that was written, in the order they were written.
#[derive(Default)]
pub struct RecordingSink {
    lines: Mutex<Vec<String>>,
}

impl RecordingSink {
    /// The lines recorded so far.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        self.lines.lock().expect("a sink no test poisoned").clone()
    }

    /// Whether any recorded line contains `needle`.
    #[must_use]
    pub fn mentions(&self, needle: &str) -> bool {
        self.lines().iter().any(|line| line.contains(needle))
    }
}

impl TraceSink for RecordingSink {
    fn write_line(&self, line: &str) {
        self.lines
            .lock()
            .expect("a sink no test poisoned")
            .push(line.to_owned());
    }
}

/// The defaults a create falls back to when the command names nothing.
#[must_use]
pub fn defaults() -> Defaults {
    Defaults {
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        provider: trogonai_harness_types::ProviderId::Gateway,
        model: ModelId::new("session/default").expect("a model name"),
        effort: ReasoningEffort::Auto,
        fast_mode: false,
        conversation_language: ConversationLanguage::default(),
    }
}

/// A create for a child that stays around between messages.
#[must_use]
pub fn a_persistent_child() -> CreateCommand {
    CreateCommand::validated(CreateInput {
        name: Some("scout".to_owned()),
        mode: Some(Mode::Persistent),
        prompt: Some("do the thing".to_owned()),
        ..CreateInput::default()
    })
    .expect("a create trogonai just built")
}

/// One started session in `store`, handed back still open for writing.
///
/// [`store_holding`] drops each session as soon as it has been started, which
/// is all a store needs. A turn needs the session itself.
#[must_use]
pub fn opened_in(store: &SessionStore, harness: &Harness, name: &str) -> LoadedWritableSession {
    let mut opened = block_on(store.root().start_conversation_session(
        DurableSessionState::new(
            session(name),
            WorkspaceRoot::new(PROJECT).expect("an absolute root"),
            UnixMillis::new(1),
            preferences(),
        ),
        &LogOptions::default(),
        &harness.host(),
    ))
    .expect("a fresh conversation session");
    block_on(attach_loaded_writable_child_capability(
        store.root().display_root(),
        &mut opened,
    ))
    .expect("a child hold beside the session");
    opened
}

/// What a resume of a child's session is allowed to do, for a test with no
/// opinion about it.
#[must_use]
pub fn resume() -> ResumeOptions {
    ResumeOptions {
        allow_large_legacy: false,
        seed_preferences: None,
        log: LogOptions::default(),
        keep_recorded_workspace: false,
    }
}

/// The three collaborators a recovery pass resumes children through.
///
/// Shared rather than rebuilt per test module: every caller of
/// [`Runtime::recover_if_needed`] and [`Runtime::host_exit`] needs one, and a
/// second copy of it would be a second chance to give one test module a
/// different `wait` from the store its sessions came from.
#[must_use]
pub fn access<'a>(resume: &'a ResumeOptions, start: &'a ChildSessionStart) -> ResumeAccess<'a> {
    ResumeAccess {
        resume,
        images: &NoImages,
        wait: &start.wait,
    }
}
