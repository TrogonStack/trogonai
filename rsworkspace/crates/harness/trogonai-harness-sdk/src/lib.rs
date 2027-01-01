#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! Local Rust session facade over the production trogonai session runtime.

#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "the canonical record, the durable queue and the queued activation each name the others' types, so the coupling runs both ways by design"
    )
)]

mod canonical;
pub mod capabilities;
mod composition;
mod constants;
mod observations;
mod queue;
mod queued_activation;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context, Poll};

use futures_core::Stream;
use futures_util::StreamExt;
use trogonai_harness_acp::embedding::{SessionRuntime, TurnTask};
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_types::{ContentHash, ContentHasher};

pub use queued_activation::{
    ClaimRequest, HandoffError, QueuedClaimSource, QueuedSessionClient, QueuedSessionHost, SchedulerBounds,
    WorkerBinding,
};

pub use queue::{DurableIntake, JournalCapability, QueueError, QueueSnapshot, QueuedInputId, QueuedReceipt};

pub use trogonai_harness_acp::embedding::CancellationHandle;
pub use trogonai_harness_acp::jsonrpc::ProviderFailure;
pub use trogonai_harness_acp::prompt::permission_option::PermissionOption;
pub use trogonai_harness_contracts::{PermissionAction, PermissionMode};
pub use trogonai_harness_host::{Clock, Entropy, Environment, Host, Timer};
pub use trogonai_harness_output::session_event::{
    EventEnvelope, EventSequence, PermissionRequestId, SessionEvent, TextOrigin,
};
pub use trogonai_harness_permissions::{PermissionRule, PermissionRuleSet};
pub use trogonai_harness_types::lifecycle::TurnPresentationOutcome;
pub use trogonai_harness_types::{ModelId, SessionId, TurnTokens};

/// Application-supplied provider contracts, independent of any HTTP client.
pub mod provider;

/// Explicit, bounded host-supplied skill capabilities for SDK profiles.
pub mod skills;

/// Typed lifecycle hook runtime and handler contracts for SDK profiles.
pub mod hooks;

/// Typed per-model-call policy hooks and plugins for SDK profiles.
pub mod model_call;

/// Typed task-contract and contract-checker capabilities for SDK profiles.
pub mod contract;

/// Typed host-supplied project context providers for SDK profiles.
pub mod context;

/// Typed host-supplied web search providers for SDK profiles.
pub mod search;

/// Why session admission or execution could not complete.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A selected host capability has no implementation.
    #[error("SDK capability is not implemented: {0}")]
    NotImplemented(&'static str),
    /// A required configuration value was omitted.
    #[error("missing SDK configuration: {0}")]
    MissingConfiguration(&'static str),
    /// An input cannot be admitted.
    #[error("invalid SDK input: {0}")]
    InvalidInput(&'static str),
    /// An identified command was retried with changed input.
    #[error("request identity conflicts with earlier input")]
    RequestConflict,
    /// The session already has an active invocation.
    #[error("session is busy")]
    Busy,
    /// The session cannot retain a complete observation stream.
    #[error("observation retention limit reached")]
    ObservationLimit,
    /// A complete authoritative terminal outcome is unavailable.
    #[error("terminal outcome is unavailable")]
    OutcomeUnavailable,
    /// Canonical completed-session loading was refused.
    #[error("session reopen refused: {0}")]
    Reopen(#[from] SessionReopenError),
    /// A permission answer does not match this session's pending question.
    #[error("permission response refused: {0}")]
    PermissionResponse(#[from] PermissionResponseError),
    /// Durable intake or observation was refused.
    #[error("durable queue refused the operation: {0}")]
    Queue(#[from] QueueError),
    /// The model provider failed the turn. The session itself is intact and
    /// admits another prompt under a new identity.
    #[error("model provider failed the turn: {}", .0.reason())]
    Provider(ProviderFailure),
    /// The real session or host refused the operation.
    #[error("session runtime refused the operation: {0}")]
    Runtime(String),
}

/// Typed refusal at the canonical completed-session boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SessionReopenError {
    /// The selected state root has no record for this exact session.
    #[error("session was not found in the selected state root")]
    NotFound,
    /// Canonical bytes are malformed or name a different session.
    #[error("stored canonical session state is invalid")]
    InvalidState,
    /// The stored workspace differs from the currently admitted workspace.
    #[error("stored session workspace does not match the admitted workspace")]
    WorkspaceMismatch,
    /// The explicitly selected native state capability is unavailable.
    #[error("selected native state storage is unavailable")]
    Unavailable,
}

/// A typed refusal before delivering a permission answer to the runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PermissionResponseError {
    /// The observed question belongs to another session.
    #[error("permission question belongs to another session")]
    WrongSession,
    /// The question was never pending or is already settled or cancelled.
    #[error("permission question is not pending")]
    NotPending,
    /// Observed tool identity or exact arguments were changed.
    #[error("permission question details do not match")]
    QuestionMismatch,
}

/// Exact observed question and selected core permission option.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionAnswer {
    /// Session from the observation envelope.
    pub session_id: SessionId,
    /// Session-scoped permission correlation identity.
    pub request_id: PermissionRequestId,
    /// Provider tool-call identity from the question.
    pub call_id: provider::ToolCallId,
    /// Exact registered tool from the question.
    pub tool_name: provider::ToolName,
    /// Exact original arguments from the question.
    pub arguments_json: String,
    /// Core choice to deliver once the question is validated.
    pub choice: PermissionOption,
}

impl PermissionAnswer {
    fn fingerprint(&self) -> ContentHash {
        let mut hash = ContentHasher::new();
        hash.update(&self.request_id.get().to_le_bytes());
        for field in [
            self.session_id.as_str(),
            self.call_id.as_str(),
            self.tool_name.as_str(),
            self.arguments_json.as_str(),
            self.choice.option_id(),
        ] {
            hash.update(&field.len().to_le_bytes());
            hash.update(field.as_bytes());
        }
        hash.finish()
    }
}

/// Capabilities opened by an explicitly selected local host adapter.
pub struct HostCapabilities {
    /// Filesystem, network and process authority provided to the runtime.
    pub platform: Host,
    /// Waits owned by the selected host.
    pub timer: Arc<dyn Timer>,
    /// Host-owned session identity entropy.
    pub entropy: Arc<dyn Entropy>,
    /// Explicit startup environment, separate from global process settings.
    pub environment: Arc<dyn Environment>,
}

/// An explicitly admitted native session directory, separate from tool authority.
pub struct CanonicalSessions {
    pub(crate) directory: Arc<dyn trogonai_harness_host::PrivateDirHandle>,
    pub(crate) display_root: PathBuf,
}

impl CanonicalSessions {
    /// Retains an existing directory handle without resolving or creating state.
    pub fn admitted(
        directory: Arc<dyn trogonai_harness_host::PrivateDirHandle>,
        display_root: PathBuf,
    ) -> Result<Self, Error> {
        if !display_root.is_absolute() {
            return Err(Error::InvalidInput("sessions root must be absolute"));
        }
        Ok(Self {
            directory,
            display_root,
        })
    }
}

/// Opens capabilities only; this does not replace the session engine.
pub trait LocalHostFactory {
    /// Registers staged write tools confined to the canonical workspace.
    /// A host must explicitly implement this grant.
    fn register_file_writes(
        &self,
        _tools: &mut trogonai_harness_tooling::Registry,
        _workspace: &Path,
        _clock: Arc<dyn Clock>,
        _tracer: Arc<trogonai_harness_host::Tracer>,
    ) -> Result<(), Error> {
        Err(Error::NotImplemented("workspace file writes"))
    }

    /// Opens the host services required by the selected profile.
    fn open(&self) -> Result<HostCapabilities, Error>;

    /// Opens only explicitly admitted canonical storage; volatile hosts omit it.
    fn canonical_sessions(&self) -> Result<Option<CanonicalSessions>, Error> {
        Ok(None)
    }

    /// Registers the workspace file tools this host serves into `tools`,
    /// admitted to `workspace` alone, reaching it through `directories`, the
    /// directory tree this host's capabilities carry when it has one, and
    /// `files`, the same files by path, for search.
    ///
    /// Reading a workspace is a side effect the host grants, so the runtime
    /// has no file tools of its own: a host that serves none, as the default
    /// does, gives its sessions none. The native host serves `read_file`,
    /// `list_files`, `grep_files` and `glob_files` from their components.
    ///
    /// # Errors
    ///
    /// Returns why the host's file tools could not be served.
    fn register_file_tools(
        &self,
        tools: &mut trogonai_harness_tooling::Registry,
        workspace: &std::path::Path,
        directories: Option<Arc<dyn trogonai_harness_host::DirectoryTree>>,
        files: Arc<dyn trogonai_harness_host::FileSystem>,
        clock: Arc<dyn trogonai_harness_host::Clock>,
        tracer: Arc<trogonai_harness_host::Tracer>,
    ) -> Result<(), Error> {
        let _ = (tools, workspace, directories, files, clock, tracer);
        Ok(())
    }
}

/// A workspace profile that starts read-only.
#[derive(Clone)]
pub struct HostProfile {
    services: capabilities::Services,
    workspace: PathBuf,
    factory: Rc<dyn LocalHostFactory>,
    canonical_sessions: bool,
    permission_mode: PermissionMode,
    permission_rules: Option<PermissionRuleSet>,
    skills: Option<skills::SkillCatalog>,
    lifecycle_hooks: Option<hooks::HookRuntimeView>,
    model_call_hook: Option<Arc<dyn model_call::ModelCallHook>>,
    contract_checker: Option<contract::ContractCheckerOpener>,
    task_contract: Option<contract::TaskContract>,
    context_provider: Option<Arc<dyn context::ContextProvider>>,
    search_provider: Option<Arc<dyn search::SearchProvider>>,
}

impl HostProfile {
    /// Describes a profile without opening services or admitting execution.
    pub fn volatile_read_only(workspace: PathBuf, factory: Rc<dyn LocalHostFactory>) -> Result<Self, Error> {
        if !workspace.is_absolute() {
            return Err(Error::InvalidInput("workspace must be absolute"));
        }
        Ok(Self {
            workspace,
            factory,
            services: capabilities::Services::default(),
            permission_mode: PermissionMode::Auto,
            permission_rules: None,
            canonical_sessions: false,
            skills: None,
            lifecycle_hooks: None,
            model_call_hook: None,
            contract_checker: None,
            task_contract: None,
            context_provider: None,
            search_provider: None,
        })
    }

    /// Selects canonical storage supplied by this explicit host factory.
    pub fn canonical_read_only(workspace: PathBuf, factory: Rc<dyn LocalHostFactory>) -> Result<Self, Error> {
        let mut profile = Self::volatile_read_only(workspace, factory)?;
        profile.canonical_sessions = true;
        Ok(profile)
    }

    /// The workspace selected by this profile.
    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// Selects host-owned permission mode and rules for this profile.
    pub fn with_permission_rules(mut self, mode: PermissionMode, rules: PermissionRuleSet) -> Result<Self, Error> {
        self.permission_mode = mode;
        self.permission_rules = Some(rules);
        Ok(self)
    }

    /// Explicitly exposes a bounded host-supplied skill catalog to this profile.
    ///
    /// Profiles expose no skills by default. Attaching a catalog grants no
    /// filesystem, home, workspace, credential, or plugin authority.
    pub fn with_skills(mut self, skills: skills::SkillCatalog) -> Result<Self, Error> {
        self.skills = Some(skills);
        Ok(self)
    }

    /// The explicitly admitted host-supplied skill catalog, if any.
    #[must_use]
    pub fn skills(&self) -> Option<&skills::SkillCatalog> {
        self.skills.as_ref()
    }

    /// Explicitly installs frozen lifecycle hooks for turns run under this profile.
    ///
    /// Profiles run with no lifecycle hooks by default. Installing hooks grants
    /// no additional filesystem, process, network, or permission authority.
    pub fn with_lifecycle_hooks(mut self, hooks: hooks::HookRuntimeView) -> Result<Self, Error> {
        self.lifecycle_hooks = Some(hooks);
        Ok(self)
    }

    /// Whether explicit lifecycle hooks are attached to this profile.
    #[must_use]
    pub fn has_lifecycle_hooks(&self) -> bool {
        self.lifecycle_hooks.is_some()
    }

    /// Explicitly installs a per-model-call policy hook for turns run under this profile.
    ///
    /// Profiles run with no model-call hook by default. Installing a hook grants
    /// no additional filesystem, process, network, or tool authority.
    pub fn with_model_call_hook(mut self, hook: Arc<dyn model_call::ModelCallHook>) -> Result<Self, Error> {
        self.model_call_hook = Some(hook);
        Ok(self)
    }

    /// Explicitly installs a bounded [`model_call::ModelCallPlugin`] for turns run under this profile.
    ///
    /// Profiles run with no model-call plugin by default.
    pub fn with_model_call_plugin(self, plugin: model_call::ModelCallPlugin) -> Result<Self, Error> {
        self.with_model_call_hook(plugin.hook(None))
    }

    /// Whether an explicit model-call hook or plugin is attached to this profile.
    #[must_use]
    pub fn has_model_call_hook(&self) -> bool {
        self.model_call_hook.is_some()
    }

    /// Explicitly installs a fixed [`contract::ContractChecker`] to judge task contracts.
    ///
    /// Profiles run with no contract checker by default.
    pub fn with_contract_checker(self, checker: Arc<dyn contract::ContractChecker>) -> Result<Self, Error> {
        self.with_contract_checker_opener(contract::fixed_contract_checker(checker))
    }

    /// Explicitly installs a workspace-scoped [`contract::ContractCheckerOpener`]
    /// to judge task contracts for the session's canonical workspace root.
    ///
    /// Profiles run with no contract checker by default.
    pub fn with_contract_checker_opener(mut self, opener: contract::ContractCheckerOpener) -> Result<Self, Error> {
        self.contract_checker = Some(opener);
        Ok(self)
    }

    /// Whether an explicit contract checker or opener is attached to this profile.
    #[must_use]
    pub fn has_contract_checker(&self) -> bool {
        self.contract_checker.is_some()
    }

    /// Explicitly holds sessions opened under this profile to `contract`.
    ///
    /// Requires a contract checker installed through [`Self::with_contract_checker`]
    /// or [`Self::with_contract_checker_opener`]; building a [`System`] without
    /// one fails closed with [`Error::MissingConfiguration`].
    pub fn with_task_contract(mut self, contract: contract::TaskContract) -> Result<Self, Error> {
        self.task_contract = Some(contract);
        Ok(self)
    }

    /// The explicitly attached task contract, if any.
    #[must_use]
    pub fn task_contract(&self) -> Option<&contract::TaskContract> {
        self.task_contract.as_ref()
    }

    /// Explicitly installs a typed host-supplied project context provider.
    ///
    /// Profiles use an empty context provider by default and never probe disk
    /// instruction files.
    pub fn with_context_provider(mut self, provider: Arc<dyn context::ContextProvider>) -> Result<Self, Error> {
        self.context_provider = Some(provider);
        Ok(self)
    }

    /// Whether an explicit project context provider is attached to this profile.
    #[must_use]
    pub fn has_context_provider(&self) -> bool {
        self.context_provider.is_some()
    }

    /// Explicitly installs a host-supplied web search provider and admits the
    /// `web_search` tool under this profile's permission mode and rules.
    ///
    /// Profiles expose no web search tool and grant no network search authority
    /// by default.
    pub fn with_search_provider(mut self, provider: Arc<dyn search::SearchProvider>) -> Result<Self, Error> {
        self.search_provider = Some(provider);
        Ok(self)
    }

    /// Whether an explicit web search provider is attached to this profile.
    #[must_use]
    pub fn has_search_provider(&self) -> bool {
        self.search_provider.is_some()
    }
}

/// Shared host/model configuration with no background executor of its own.
#[derive(Clone)]
pub struct System {
    profile: HostProfile,
    model: ModelId,
    model_metadata: Option<provider::ModelMetadata>,
    provider: Arc<dyn provider::StreamProvider>,
}

/// Pure configuration for a local system.
#[derive(Default)]
pub struct SystemBuilder {
    profile: Option<HostProfile>,
    model: Option<ModelId>,
    model_metadata: Option<provider::ModelMetadata>,
    provider: Option<Arc<dyn provider::StreamProvider>>,
}

impl System {
    /// Starts configuring a local system without side effects.
    pub fn builder() -> SystemBuilder {
        SystemBuilder::default()
    }

    /// Opens the real production session without making a provider request.
    pub async fn open(&self) -> Result<Session, Error> {
        composition::open(self).await
    }

    /// Loads an exact completed session without starting or resuming work.
    pub async fn reopen(&self, id: &SessionId) -> Result<Session, Error> {
        composition::reopen(self, id).await
    }
}

impl SystemBuilder {
    /// Selects host capabilities and their admitted workspace.
    pub fn host(mut self, profile: HostProfile) -> Self {
        self.profile = Some(profile);
        self
    }

    /// Selects the model served by the supplied provider.
    pub fn model(mut self, model: ModelId) -> Self {
        self.model = Some(model);
        self
    }

    /// Supplies immutable host-admitted metadata for the selected provider model.
    pub fn model_metadata(mut self, metadata: provider::ModelMetadata) -> Self {
        self.model_metadata = Some(metadata);
        self
    }

    /// Installs a host-managed provider with no credential string in this API.
    pub fn provider(mut self, provider: Arc<dyn provider::StreamProvider>) -> Self {
        self.provider = Some(provider);
        self
    }

    /// Validates configuration without opening a session or starting work.
    pub fn build(self) -> Result<System, Error> {
        let profile = self.profile.ok_or(Error::MissingConfiguration("host"))?;
        let model = self.model.ok_or(Error::MissingConfiguration("model"))?;
        let provider = self.provider.ok_or(Error::MissingConfiguration("provider"))?;
        if profile.task_contract.is_some() && profile.contract_checker.is_none() {
            return Err(Error::MissingConfiguration("contract_checker"));
        }
        if self
            .model_metadata
            .as_ref()
            .is_some_and(|metadata| metadata.id != model)
        {
            return Err(Error::InvalidInput("model metadata does not match selected model"));
        }
        Ok(System {
            profile,
            model,
            model_metadata: self.model_metadata,
            provider,
        })
    }
}

/// One session-scoped, caller-selected command identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestId(trogonai_harness_contracts::OperationId);

impl RequestId {
    /// Validates an identity within the production command-receipt bound.
    pub fn new(value: impl Into<String>) -> Result<Self, Error> {
        trogonai_harness_contracts::OperationId::new(value)
            .map(Self)
            .map_err(|_| Error::InvalidInput("request identity must satisfy production OperationId admission"))
    }

    /// The exact identity supplied by the caller.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// Identified input for one ordinary text turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    id: RequestId,
    text: String,
}

impl Prompt {
    /// Binds the exact text to the caller-selected identity.
    pub fn identified(id: RequestId, text: impl Into<String>) -> Self {
        Self { id, text: text.into() }
    }

    /// The request identity.
    pub fn id(&self) -> &RequestId {
        &self.id
    }
}

/// Terminal or pending command state at the production session boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandDisposition {
    /// Admitted work has not reached a terminal state.
    Pending,
    /// The command completed successfully.
    Accepted,
    /// The command was refused or failed.
    Rejected,
    /// No trustworthy terminal receipt is available.
    Unknown,
}

/// A session-scoped command receipt, separate from conversational text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandReceipt {
    /// Exact caller identity.
    pub request_id: RequestId,
    /// Terminal or pending runtime disposition.
    pub disposition: CommandDisposition,
}

/// One local-executor session backed by the existing production runtime.
pub struct Session {
    runtime: Rc<SessionRuntime<OfflineTransport>>,
    observations: Rc<observations::Observations>,
    store: canonical::SelectedStore,
    active: Cell<bool>,
    commands: RefCell<BTreeMap<String, CommandRecord>>,
}

struct CommandRecord {
    input: CommandInput,
    outcome: Option<Result<OutcomeMetadata, ProviderFailure>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CommandInput {
    Prompt(ContentHash),
    Permission(ContentHash),
}

#[derive(Clone)]
struct OutcomeMetadata {
    outcome: TurnPresentationOutcome,
    stop_reason: StopReason,
    tokens: TurnTokens,
    after_sequence: EventSequence,
}

impl Session {
    /// The identity created by the real session backend.
    pub fn id(&self) -> &SessionId {
        self.runtime.id()
    }

    /// Obtains cancellation independently of the runtime's mutable state lock.
    pub fn cancellation_handle(&self) -> Result<CancellationHandle, Error> {
        Ok(self.runtime.cancellation_handle())
    }

    /// Answers the exact observed question under one retained command identity.
    pub fn respond_permission(&self, request_id: RequestId, answer: PermissionAnswer) -> Result<CommandReceipt, Error> {
        let input = CommandInput::Permission(answer.fingerprint());
        let previous = self
            .commands
            .borrow()
            .get(request_id.as_str())
            .map(|record| record.input);
        if let Some(previous) = previous {
            if previous != input {
                return Err(Error::RequestConflict);
            }
        } else {
            if self.runtime.result(request_id.as_str()).disposition
                != trogonai_harness_acp::embedding::Disposition::Unknown
            {
                return Err(Error::RequestConflict);
            }
            if answer.session_id != *self.id() {
                return Err(PermissionResponseError::WrongSession.into());
            }
            if !self.active.get() || self.runtime.is_cancelled() || !self.runtime.has_pending_permission() {
                return Err(PermissionResponseError::NotPending.into());
            }
            self.observations.validate_permission(&answer)?;
        }
        let result = self
            .runtime
            .respond_permission(request_id.as_str(), answer.request_id, answer.choice);
        if self.runtime.result(request_id.as_str()).disposition != trogonai_harness_acp::embedding::Disposition::Unknown
        {
            self.commands
                .borrow_mut()
                .entry(request_id.as_str().to_owned())
                .or_insert(CommandRecord { input, outcome: None });
        }
        match result.disposition {
            trogonai_harness_acp::embedding::Disposition::Accepted => self.receipt(&request_id),
            _ if result.message.as_deref() == Some("permission request is not pending in this session") => {
                Err(PermissionResponseError::NotPending.into())
            }
            _ => Err(Error::Runtime(
                result
                    .message
                    .unwrap_or_else(|| "permission response was not admitted".to_owned()),
            )),
        }
    }

    /// Admits one invocation without starting a second engine or executor.
    pub async fn start(&self, prompt: Prompt) -> Result<Run<'_>, Error> {
        if self.active.replace(true) {
            return Err(Error::Busy);
        }
        let mut admission = Admission {
            active: &self.active,
            transferred: false,
        };
        let fingerprint = CommandInput::Prompt(ContentHash::of(prompt.text.as_bytes()));
        let prior = {
            let commands = self.commands.borrow();
            match commands.get(prompt.id.as_str()) {
                Some(record) if record.input != fingerprint => return Err(Error::RequestConflict),
                Some(record) => record.outcome.clone().transpose().map_err(Error::Provider)?,
                None => None,
            }
        };
        if prior.is_none() {
            self.store
                .confirm_active()
                .await
                .map_err(|_| Error::Runtime("canonical session writer is unavailable".to_owned()))?;
        }
        let start = if prior.is_some() {
            self.observations.cursor()
        } else {
            self.observations.begin()
        };
        let (receipt, task) = self.runtime.prompt(prompt.id.as_str(), &prompt.text, &[]).await;
        let Some(task) = task else {
            if receipt.disposition != trogonai_harness_acp::embedding::Disposition::Accepted {
                return Err(Error::Runtime(
                    receipt.message.unwrap_or_else(|| "prompt was not admitted".to_owned()),
                ));
            }
            return Ok(Run {
                session: self,
                request: prompt.id,
                task: None,
                start,
                cursor: start,
                replay: Some(prior.ok_or(Error::OutcomeUnavailable)?),
                stream_done: true,
                owns_turn: false,
            });
        };
        self.commands.borrow_mut().insert(
            prompt.id.as_str().to_owned(),
            CommandRecord {
                input: fingerprint,
                outcome: None,
            },
        );
        admission.transferred = true;
        Ok(Run {
            session: self,
            request: prompt.id,
            task: Some(task),
            start,
            cursor: start,
            replay: None,
            stream_done: false,
            owns_turn: true,
        })
    }

    /// Looks up a command without invoking the provider or a tool.
    pub fn receipt(&self, id: &RequestId) -> Result<CommandReceipt, Error> {
        let receipt = self.runtime.result(id.as_str());
        Ok(CommandReceipt {
            request_id: id.clone(),
            disposition: match receipt.disposition {
                trogonai_harness_acp::embedding::Disposition::Pending => CommandDisposition::Pending,
                trogonai_harness_acp::embedding::Disposition::Accepted => CommandDisposition::Accepted,
                trogonai_harness_acp::embedding::Disposition::Rejected => CommandDisposition::Rejected,
                trogonai_harness_acp::embedding::Disposition::Unknown => CommandDisposition::Unknown,
            },
        })
    }
}

struct Admission<'a> {
    active: &'a Cell<bool>,
    transferred: bool,
}

impl Drop for Admission<'_> {
    fn drop(&mut self) {
        if !self.transferred {
            self.active.set(false);
        }
    }
}

/// The owner of one admitted turn and its bounded observations.
pub struct Run<'session> {
    session: &'session Session,
    request: RequestId,
    task: Option<TurnTask>,
    start: EventSequence,
    cursor: EventSequence,
    replay: Option<OutcomeMetadata>,
    stream_done: bool,
    owns_turn: bool,
}

impl Stream for Run<'_> {
    type Item = Result<EventEnvelope, Error>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.stream_done {
            return Poll::Ready(None);
        }
        if self.session.observations.failed() {
            self.task.take();
            self.stream_done = true;
            return Poll::Ready(
                self.session
                    .observations
                    .take_error()
                    .then_some(Err(Error::ObservationLimit)),
            );
        }
        if let Some(event) = self.session.observations.next(self.cursor) {
            self.cursor = event.seq;
            return Poll::Ready(Some(Ok(event)));
        }
        if let Some(task) = self.task.as_mut()
            && task.as_mut().poll(context).is_ready()
        {
            self.task.take();
        }
        if self.session.observations.failed() {
            self.task.take();
            self.stream_done = true;
            return Poll::Ready(
                self.session
                    .observations
                    .take_error()
                    .then_some(Err(Error::ObservationLimit)),
            );
        }
        if let Some(event) = self.session.observations.next(self.cursor) {
            self.cursor = event.seq;
            return Poll::Ready(Some(Ok(event)));
        }
        if self.task.is_none() {
            self.stream_done = true;
            Poll::Ready(None)
        } else {
            Poll::Pending
        }
    }
}

impl Run<'_> {
    /// Drives remaining work and returns its terminal receipt without retrying it.
    ///
    /// # Errors
    /// [`Error::Provider`] when the model provider failed the turn, and
    /// [`Error::Runtime`] when the session or its host did.
    pub async fn finish(mut self) -> Result<TurnOutcome, Error> {
        while let Some(event) = self.next().await {
            event?;
        }
        let receipt = self.session.receipt(&self.request)?;
        if receipt.disposition != CommandDisposition::Accepted {
            if let Some(failure) = self.session.observations.provider_failure() {
                if let Some(record) = self.session.commands.borrow_mut().get_mut(self.request.as_str()) {
                    record.outcome = Some(Err(failure));
                }
                return Err(Error::Provider(failure));
            }
            return Err(Error::Runtime(
                "the production command did not complete successfully".to_owned(),
            ));
        }
        let outcome = if let Some(replay) = &self.replay {
            TurnOutcome {
                receipt,
                outcome: replay.outcome,
                stop_reason: replay.stop_reason,
                text: String::new(),
                tokens: replay.tokens,
                after_sequence: replay.after_sequence,
            }
        } else {
            self.session.observations.outcome(self.start, receipt)?
        };
        if let Some(record) = self.session.commands.borrow_mut().get_mut(self.request.as_str()) {
            record.outcome = Some(Ok(OutcomeMetadata {
                outcome: outcome.outcome,
                stop_reason: outcome.stop_reason,
                tokens: outcome.tokens,
                after_sequence: outcome.after_sequence,
            }));
        }
        if self.owns_turn {
            self.session.active.set(false);
        }
        self.owns_turn = false;
        Ok(outcome)
    }
}

impl Drop for Run<'_> {
    fn drop(&mut self) {
        if self.owns_turn {
            if self.task.is_some() {
                self.session.runtime.cancellation_handle().cancel();
            }
            self.task.take();
            self.session.active.set(false);
        }
    }
}

/// Why the production prompt handler ended this invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// The model completed the turn.
    EndTurn,
    /// The provider output allowance was exhausted.
    MaxOutputTokens,
    /// The configured model-step budget was exhausted.
    MaxModelTurns,
    /// The model refused the request.
    Refused,
    /// The invocation was cancelled.
    Cancelled,
}

/// Terminal turn data retained independently of rendered output.
#[derive(Debug, Clone)]
pub struct TurnOutcome {
    /// The production command receipt.
    pub receipt: CommandReceipt,
    /// The observed terminal outcome.
    pub outcome: TurnPresentationOutcome,
    /// Exact production prompt-handler stop reason.
    pub stop_reason: StopReason,
    /// Original assistant text only.
    pub text: String,
    /// Provider token counts for this turn.
    pub tokens: TurnTokens,
    /// Last observation belonging to this invocation.
    pub after_sequence: EventSequence,
}
