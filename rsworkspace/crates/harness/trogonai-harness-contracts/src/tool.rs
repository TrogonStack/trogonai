//! The tool contract.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use trogonai_harness_host::Host;
use trogonai_harness_types::{
    ContentHash, McpToolBinding, ReadCoverage, SessionId, ToolActivityKind, ToolImage, ToolName, ToolOutputFragment,
    ToolUsage, WebFetchCompletion, WebSearchCompletion,
};

pub use crate::tool_spec::{
    AdmittedToolInvocation, ApprovalPolicy, ObservedEntry, PermissionTarget, ShellSession, TargetEntries,
    TargetEntryKind, ToolContext, ToolDeadline, ToolResultError, ToolResultFailure, ToolResultStore, ToolRisk,
    ToolSpec,
};

use crate::command::CapturedCommandHost;
use crate::mutation::MutationInput;
use crate::presentation::CallPresentation;
use crate::reads::ReadRecord;

/// A tool that failed.
///
/// Every arm is something the model should see and can react to, which is why
/// these carry prose rather than codes. `ToolError` is deliberately not
/// `#[non_exhaustive]`: dispatch matches on it to decide what reaches the model.
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    /// Arguments did not match the schema.
    #[error("invalid arguments: {0}")]
    InvalidArguments(String),
    /// A permission rule refused the call.
    #[error("{0}")]
    Denied(String),
    /// The host lacks a capability the tool needs.
    #[error("unavailable in this environment: {0}")]
    Unsupported(String),
    /// The call was cancelled.
    #[error("cancelled")]
    Cancelled,
    /// The tool ran and failed.
    #[error("{0}")]
    Failed(String),
    /// The tool ran, failed, and reported something besides why.
    ///
    /// What discovery could not read is worth saying whether or not the skill that was asked
    /// for turned up, and a failure that could not say it would lose the only account of a root
    /// nobody could open.
    #[error("{message}")]
    Reported {
        /// Why the call failed, in the words the model reads.
        message: String,
        /// What the call reported besides the failure.
        observations: Box<ToolObservations>,
    },
}

impl ToolError {
    /// The same failure, also reporting the requests the call sent before it
    /// failed, so they are counted even though the call came to nothing.
    ///
    /// A failure that says nothing but why becomes one that reports; the model
    /// reads the same words. A refusal or a cancellation is left as it is: what
    /// it means to the turn matters more than what it cost.
    #[must_use]
    pub fn with_network_calls(self, calls: Vec<trogonai_harness_types::web::ToolNetworkCall>) -> Self {
        if calls.is_empty() {
            return self;
        }
        match self {
            Self::Failed(message) => Self::Reported {
                message,
                observations: Box::new(ToolObservations {
                    network_calls: calls,
                    ..ToolObservations::default()
                }),
            },
            Self::Reported {
                message,
                mut observations,
            } => {
                observations.network_calls.extend(calls);
                Self::Reported { message, observations }
            }
            other => other,
        }
    }
}

/// What a call learned about a file it read.
///
/// The tool is the only thing that holds the bytes long enough to digest them, and the tracker
/// this ends up in belongs to whoever is running the session, so the observation travels back
/// out with the result rather than the tracker travelling in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRead {
    /// The file that was read, as the tool resolved it.
    pub path: std::path::PathBuf,
    /// When the host said it was last modified, if the host tracks that.
    pub modified: Option<std::time::SystemTime>,
    /// The digest of the bytes that were read.
    pub content_hash: ContentHash,
}

/// What a call reported on its way out, besides its answer.
///
/// There the caller lends dispatch a slot per report, dispatch lends the tool one of its own
/// for any slot the caller left empty, and the value comes back out on `DispatchResult` either
/// way.
///
/// Grouped, and kept apart from [`ToolOutcome::coverage`] and
/// [`ToolOutcome::read`], because these three pass through dispatch untouched on
/// their way to whoever is running the session, while those two are consumed
/// there: one is folded into the result memory and the other is recorded against
/// the read tracker. A field dispatch reads and a field dispatch only carries
/// are different kinds of thing to hold.
///
/// Held behind a box on the outcome, like `ToolResultArtifacts` is on
/// `ToolResultMemory` and for the same reason: three tools in the whole registry
/// ever fill one in, and every other call would otherwise carry the room for
/// them back from every call it makes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolObservations {
    /// What a provider-run tool spent on the model call inside it.
    #[serde(default)]
    pub usage: Option<ToolUsage>,
    /// What a search that went out to the web cost.
    #[serde(default)]
    pub web_search: Option<WebSearchCompletion>,
    /// What a page that was fetched from the web came back as.
    #[serde(default)]
    pub web_fetch: Option<WebFetchCompletion>,
    /// The tool this call put in front of the model, for the calls that add one.
    ///
    /// Last report wins, as it does there: the sink writes both fields into one slot, so a call
    /// that selects twice has selected the second.
    #[serde(default)]
    pub selected_dynamic_tool: Option<SelectedDynamicTool>,
    /// What this call asked to have said to the model besides its own answer.
    ///
    /// A list rather than a slot because one call already reports two: the skill tool reports
    /// its context notice and its diagnostic notice separately, and a slot would silently keep
    /// only the diagnostic one.
    #[serde(default)]
    pub context_notices: Vec<String>,
    /// Why this call ends the turn, for the calls that end one.
    #[serde(default)]
    pub turn_ending: Option<TurnEnding>,
    /// What the model is told this result was, when it is not ordinary.
    #[serde(default)]
    pub model_content_kind: ModelContentKind,
    /// The structured record of a command this call ran, as JSON, for the
    /// calls that ran one.
    ///
    /// The model reads the command's output as text. A client can draw an exit
    /// code and a duration from this instead of parsing that text, and it has
    /// to travel here because dispatch hands on only what a call reported.
    #[serde(default)]
    pub command_result_json: Option<String>,
    /// What became of the command this call ran for a code-mode program, for a
    /// tool that [ran it to its end](ScriptCommands::running_to_the_end).
    #[serde(default)]
    pub command_run: Option<crate::CommandRun>,
    /// Every request this call sent out to the network, failed ones included.
    #[serde(default)]
    pub network_calls: Vec<trogonai_harness_types::web::ToolNetworkCall>,
    /// The Agent Skill this call loaded, or the resource of one it read, so
    /// telemetry can say which skill a turn ran under.
    #[serde(default)]
    pub skill: Option<trogonai_harness_types::skill_use::SkillUse>,
}

/// What the model is told a successful tool result was, besides its text.
///
/// Only a skill that finished loading marks itself as complete; everything else stays ordinary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelContentKind {
    /// A normal tool result.
    #[default]
    Ordinary,
    /// A skill whose full text is the result.
    CompleteSkill,
}

/// Why a call ends the turn instead of letting the model take another step.
///
/// One value rather than a bool and a string, because neither is ever set without the other and
/// the word is the only thing that says which ending this was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnEnding {
    /// An MCP server is waiting on answers before it will run.
    McpInputRequired,
}

impl TurnEnding {
    /// The word recorded beside the result for this ending.
    #[must_use]
    pub const fn detail(self) -> &'static str {
        match self {
            Self::McpInputRequired => "McpInputRequired",
        }
    }
}

/// A tool that became callable because of the call that reported it.
///
/// The two travel together because neither is usable alone: the schema is what gets advertised,
/// and the name is what the model has to say to reach it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectedDynamicTool {
    /// What the model calls it.
    pub name: ToolName,
    /// The schema the model is shown, as JSON text.
    pub schema_json: String,
    /// Which catalog advertised it, when the runtime behind it vouched for one.
    ///
    /// A selection is only good for the catalog it was read out of, so the
    /// binding travels with the advertisement rather than being looked up again
    /// when the model calls the tool a step later.
    #[serde(default)]
    pub binding: Option<McpToolBinding>,
}

/// What a tool produced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolOutcome {
    /// Text fed back to the model.
    pub content: String,
    /// Complete text available only to a caller with actual result-storage authority.
    #[serde(skip)]
    pub durable_text: Option<trogonai_harness_types::DurableToolText>,
    /// Images delivered beside the text.
    #[serde(default)]
    pub images: Vec<ToolImage>,
    /// Structured values and resource links delivered beside the text projection.
    #[serde(default)]
    pub output_fragments: Vec<ToolOutputFragment>,
    /// Whether the tool reported this rich result as a failure.
    #[serde(default)]
    pub is_error: bool,
    /// Paths this call created, changed, or removed, for the change tracker.
    #[serde(default)]
    pub touched_paths: Vec<std::path::PathBuf>,
    /// How much of a file the model was shown, for the calls that read one.
    ///
    /// Only the tool knows this. Dispatch sees a string and cannot tell an
    /// excerpt from a whole file, and the mutation contract that later asks
    /// whether an edit was authorized against everything the model saw has
    /// nowhere else to get the answer.
    #[serde(default)]
    pub coverage: Option<ReadCoverage>,
    /// The file this call read, when it read one.
    #[serde(default)]
    pub read: Option<FileRead>,
    /// What the call reported besides its answer, when it reported anything.
    #[serde(default)]
    pub observations: Option<Box<ToolObservations>>,
    /// Replay authority survives even when the model-facing text is truncated.
    #[serde(default)]
    pub artifacts: Option<Box<trogonai_harness_types::ToolResultArtifacts>>,
}

impl ToolOutcome {
    /// An outcome that touched nothing.
    #[must_use]
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            durable_text: None,
            images: Vec::new(),
            output_fragments: Vec::new(),
            is_error: false,
            touched_paths: Vec::new(),
            coverage: None,
            read: None,
            observations: None,
            artifacts: None,
        }
    }

    /// Adds images that are delivered beside this outcome's text.
    #[must_use]
    pub fn with_images(mut self, images: Vec<ToolImage>) -> Self {
        self.images = images;
        self
    }

    /// Adds typed non-text boundaries retained from a rich result.
    #[must_use]
    pub fn with_output_fragments(mut self, fragments: Vec<ToolOutputFragment>) -> Self {
        self.output_fragments = fragments;
        self
    }

    /// Marks a rich outcome as a tool-reported failure.
    #[must_use]
    pub fn as_error(mut self) -> Self {
        self.is_error = true;
        self
    }

    /// Records a path this call affected.
    #[must_use]
    pub fn touching(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        self.touched_paths.push(path.into());
        self
    }

    /// Records how much of a file this call showed the model.
    #[must_use]
    pub fn covering(mut self, coverage: ReadCoverage) -> Self {
        self.coverage = Some(coverage);
        self
    }

    /// Records the file this call read, for the freshness record.
    #[must_use]
    pub fn reading(mut self, read: FileRead) -> Self {
        self.read = Some(read);
        self
    }

    /// Records what the model call inside this tool spent.
    #[must_use]
    pub fn reporting_usage(mut self, usage: ToolUsage) -> Self {
        self.reports().usage = Some(usage);
        self
    }

    /// Records what a search this call ran on the web cost.
    #[must_use]
    pub fn reporting_web_search(mut self, completion: WebSearchCompletion) -> Self {
        self.reports().web_search = Some(completion);
        self
    }

    /// Records what a page this call fetched from the web came back as.
    #[must_use]
    pub fn reporting_web_fetch(mut self, completion: WebFetchCompletion) -> Self {
        self.reports().web_fetch = Some(completion);
        self
    }

    /// Records the requests this call sent out to the network.
    #[must_use]
    pub fn reporting_network_calls(
        mut self,
        calls: impl IntoIterator<Item = trogonai_harness_types::web::ToolNetworkCall>,
    ) -> Self {
        let mut calls = calls.into_iter().peekable();
        if calls.peek().is_some() {
            self.reports().network_calls.extend(calls);
        }
        self
    }

    /// Records the Agent Skill this call loaded, or the resource of one it read.
    #[must_use]
    pub fn using_skill(mut self, skill: trogonai_harness_types::skill_use::SkillUse) -> Self {
        self.reports().skill = Some(skill);
        self
    }

    /// Records the tool this call put in front of the model.
    #[must_use]
    pub fn selecting_tool(mut self, selected: SelectedDynamicTool) -> Self {
        self.reports().selected_dynamic_tool = Some(selected);
        self
    }

    /// Records something to say to the model besides this call's own answer.
    #[must_use]
    pub fn noticing(mut self, notice: impl Into<String>) -> Self {
        self.reports().context_notices.push(notice.into());
        self
    }

    /// Marks this result as a complete skill, for the transcript builder.
    #[must_use]
    pub fn as_complete_skill(mut self) -> Self {
        self.reports().model_content_kind = ModelContentKind::CompleteSkill;
        self
    }

    /// The reports to write into, made room for on first use.
    fn reports(&mut self) -> &mut ToolObservations {
        self.observations.get_or_insert_with(Box::default)
    }

    /// The freshness record this call produced, if it read a whole file.
    ///
    /// `None` when the call read nothing, and also when it read something and
    /// reported no coverage: a record without one would have to guess how much
    /// of the file the digest describes, and the guess it would make is the one
    /// that authorizes an overwrite.
    #[must_use]
    pub fn read_record(&self) -> Option<(&std::path::Path, ReadRecord)> {
        let read = self.read.as_ref()?;
        Some((
            read.path.as_path(),
            ReadRecord {
                modified: read.modified,
                content_hash: read.content_hash,
                coverage: self.coverage?,
            },
        ))
    }
}

/// A tool's claim on a shell command that is really a call to it.
///
/// Separate from [`Tool`] rather than two more defaulted methods on it, because the two halves
/// are useless apart: a tool that recognises a command and cannot run it, or runs one it never
/// recognises, is not a state worth being able to write down.
#[async_trait]
pub trait CommandCompatibility: Send + Sync {
    /// Whether this command line is this tool's own.
    ///
    /// Asked of every registered tool, so an implementation that answers `true`
    /// too eagerly takes commands away from the shell. Two tools claiming one
    /// command is refused rather than resolved by order.
    fn matches(&self, command: &str) -> bool;

    /// Runs the command as a call to this tool.
    ///
    /// Takes the command line rather than parsed arguments: what the tool
    /// recognised is the text, and parsing it is the tool's own business.
    async fn execute(&self, command: &str, context: &ToolContext) -> Result<ToolOutcome, ToolError>;
}

/// A tool whose call is a change to a file the contract has to see first.
///
/// Its presence is what `tool_runtime` reads to decide that a call goes through the mutation
/// path rather than straight to the tool, so it is a separate trait rather than one more
/// defaulted method: a tool either answers for a file mutation or it is not one, and there is
/// no third state to write down.
pub trait FileMutationTool: Send + Sync {
    /// The change these arguments ask for, or why they ask for nothing valid.
    ///
    /// The bounds a call has to be within are checked here too, because the
    /// reference validates between decoding and taking the input, and a caller
    /// preparing a mutation must get the same refusal a direct call would.
    fn mutation_input(&self, arguments: &serde_json::Value) -> Result<MutationInput, ToolError>;
}

/// A host-retained file change whose commit accepts no replacement input.
#[async_trait(?Send)]
pub trait RetainedFileMutation: std::fmt::Debug {
    /// Session whose admitted host invocation owns this lease.
    fn session_id(&self) -> &SessionId;
    /// Exact turn identity and bounds captured before approval.
    fn invocation(&self) -> AdmittedToolInvocation;
    /// The exact call staged before admission.
    fn call(&self) -> &trogonai_harness_types::ToolCall;
    /// Host-owned traversal proof projected for policy evaluation.
    fn proof(&self) -> &crate::mutation::ResolvedFileMutationTargets;
    /// Bounded preview of the actual retained change.
    fn preview(&self) -> &trogonai_harness_text::FileChangePreview<String>;
    /// Digest of the retained preimage, or absence.
    fn before_hash(&self) -> Option<ContentHash>;
    /// Digest of the proposed contents.
    fn after_hash(&self) -> ContentHash;
    /// The retained preimage and proposed contents, when this lease holds them.
    ///
    /// The shared loop reports a committed change the way a native commit is
    /// reported (the success line, the no-op answer, the change tracker's
    /// record) only from these. A lease that sees nothing but the preview and
    /// digests answers `None`, and its commit is reported as the host phrased it.
    fn contents(&self) -> Option<RetainedContents<'_>> {
        None
    }
    /// Commits the retained change once after typed admission, telling the
    /// host who approved it.
    async fn commit(
        &self,
        approver: &crate::mutation::MutationApprover,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<ToolOutcome, ToolError>;
}

/// The two sides of a retained change, as the host staged them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetainedContents<'a> {
    /// What the file held when it was staged, or `None` when it did not exist.
    pub before: Option<&'a str>,
    /// What the file will hold once the change commits.
    pub after: &'a str,
}

/// Shared ownership of one scoped, host-retained mutation lease.
#[derive(Debug, Clone)]
pub struct RetainedMutation(pub std::rc::Rc<dyn RetainedFileMutation>);
impl PartialEq for RetainedMutation {
    fn eq(&self, other: &Self) -> bool {
        std::rc::Rc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for RetainedMutation {}

/// A tool whose calls run commands, for a program that calls it.
///
/// What lets a program run commands is that a tool answers
/// [`Tool::script_commands`], never its name. A tool an embedder supplies has
/// no way to answer it, because what such a tool does with a command, and what
/// it leaves running, nobody here can say.
pub trait ScriptCommands {
    /// The command `arguments`, which passed [`Tool::validate`], ask for.
    ///
    /// # Errors
    ///
    /// Why a program cannot make this call, and what it can do instead: one
    /// that asks for a session, a terminal or a background process asks for
    /// something the program could not end.
    fn script_command(&self, arguments: &serde_json::Value) -> Result<crate::ScriptCommand, String>;

    /// The same tool, running each command to its end and leaving nothing of
    /// it running, and reporting it as a [`crate::CommandRun`] on
    /// [`ToolObservations::command_run`].
    fn running_to_the_end(&self) -> std::sync::Arc<dyn Tool>;
}

/// One callable tool.
///
/// Object-safe on purpose: the registry stores `Arc<dyn Tool>`, which is what
/// lets built-in tools, MCP-backed tools, and subagent tools share one dispatch
/// path without dispatch knowing any of their types.
#[async_trait(?Send)]
pub trait Tool {
    /// What the model is told.
    fn spec(&self) -> &ToolSpec;

    /// Supplies the explicit semantic arguments used for admission and history.
    ///
    /// Returns `None` when the call already has its canonical spelling or cannot
    /// be safely normalized. This does not grant authority or replace validation.
    fn canonical_arguments(&self, arguments: &serde_json::Value) -> Option<serde_json::Value> {
        let _ = arguments;
        None
    }

    /// Render a prior local call in the form this tool understood. This only
    /// affects the next model request. Admission and the journal retain the
    /// original arguments. Return None to replay the call verbatim.
    fn replay_arguments(&self, _arguments: &str) -> Option<String> {
        None
    }

    /// Returns this tool bound to one call's admitted execution authority.
    ///
    /// Most tools do not consume a typed execution authority and keep the
    /// default `None`. Command tools override this hook and downcast the
    /// opaque value to the authority type owned by their higher-level crate.
    /// Keeping the value opaque avoids making this base contracts crate
    /// depend on the tooling crate that defines command admission.
    fn with_execution_authority(&self, authority: &dyn std::any::Any) -> Option<std::sync::Arc<dyn Tool>> {
        let _ = authority;
        None
    }

    /// The root whose immutable descendants an interactive read approval covers.
    fn search_read_root<'a>(&self, arguments: &'a serde_json::Value) -> Option<&'a str> {
        let _ = arguments;
        None
    }

    /// Runs the call. `arguments` has been parsed and has passed
    /// [`Tool::validate`]; a tool whose checking needs no permission decision
    /// behind it may equally do it here and return
    /// [`ToolError::InvalidArguments`].
    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError>;

    /// Stages a host-owned change before permission, when this transport needs one.
    async fn stage_file_mutation(
        &self,
        call: &trogonai_harness_types::ToolCall,
        context: &ToolContext,
        invocation: AdmittedToolInvocation,
    ) -> Result<Option<RetainedMutation>, ToolError> {
        let _ = (call, context, invocation);
        Ok(None)
    }

    /// Runs a call carrying the identity and limits settled by admission.
    async fn call_admitted(
        &self,
        arguments: serde_json::Value,
        context: &ToolContext,
        invocation: AdmittedToolInvocation,
    ) -> Result<ToolOutcome, ToolError> {
        let _ = invocation;
        self.call(arguments, context).await
    }

    /// Runs an admitted call with its live, noninteractive read policy.
    async fn call_with_permissions(
        &self,
        arguments: serde_json::Value,
        context: &ToolContext,
        invocation: Option<AdmittedToolInvocation>,
        permissions: &dyn crate::permission::PermissionGate,
    ) -> Result<ToolOutcome, ToolError> {
        let _ = permissions;
        match invocation {
            Some(invocation) => self.call_admitted(arguments, context, invocation).await,
            None => self.call(arguments, context).await,
        }
    }

    /// Whether a code-mode program may call this tool, as `tools.<name>(arguments)`.
    ///
    /// A program's call is judged as the model's own would be, runs through the
    /// same execution path under the authority its approval produced, and is
    /// named under the program's result. A tool that says yes must be one whose
    /// effects that report can state, because the model never sees the call
    /// itself. Nobody is opted in by default: the tool, or the application that
    /// admitted it, says so.
    ///
    /// The report can state three kinds of effect: none, for a tool that is
    /// [`ToolRisk::ReadOnly`], the file change a tool declares through
    /// [`Tool::declared_file_change`], and the command a tool runs through
    /// [`Tool::script_commands`]. The runtime refuses any other tool,
    /// whatever it says here.
    fn script_callable(&self) -> bool {
        false
    }

    /// How this tool runs a command for a code-mode program, when its calls run
    /// commands and a program may ask for them.
    fn script_commands(&self) -> Option<&dyn ScriptCommands> {
        None
    }

    /// Whether this tool should be advertised to the model at all, given the
    /// host. A tool needing a subprocess declines on a host without one, so the
    /// model never calls something guaranteed to fail.
    fn is_available(&self, host: &Host) -> bool {
        let _ = host;
        true
    }

    /// Why this host cannot run the tool, for the refusal the model reads.
    ///
    /// Only consulted when [`Tool::is_available`] already said no, so the two cannot disagree
    /// about whether the tool runs, only about how much detail the refusal carries.
    fn unavailable_reason(&self, host: &Host) -> String {
        let _ = host;
        format!("{} is unavailable on this host", self.spec().name)
    }

    /// Checks the arguments before anything else looks at them.
    ///
    /// The order is the point: a permission rule is matched against a target derived from these
    /// arguments, so arguments that were never going to be accepted must not reach the gate and
    /// must not spend a prompt the user would have to answer.
    fn validate(&self, arguments: &serde_json::Value) -> Result<(), String> {
        let _ = arguments;
        Ok(())
    }

    /// How this tool handles a shell command it recognises as its own.
    ///
    /// A person who has always typed `npx skills add ...` should not have to learn a tool name
    /// to get the tool's behavior, and a model that emits the shell form should not get a worse
    /// result than one that emits the call. Only the tool knows which command lines are its
    /// own, so the recognition lives with it rather than in a table dispatch would have to
    /// maintain.
    fn command_compatibility(&self) -> Option<&dyn CommandCompatibility> {
        None
    }

    /// The change to a file this tool's calls are, when they are one.
    ///
    /// A tool that answers here is one dispatch prepares and gets approved
    /// before it runs, so the person approving sees the change rather than the
    /// arguments that would produce it.
    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        None
    }

    /// The one file change every call to this tool makes, when that is all its
    /// calls do.
    ///
    /// Wider than [`Tool::file_mutation`], which only a change of content that
    /// is staged and previewed answers: creating a directory, or removing,
    /// moving or copying an entry, is approved by its path and run directly,
    /// and is still a change somebody has to be told about.
    fn declared_file_change(&self) -> Option<crate::FileChangeKind> {
        None
    }

    /// Whether the provider runs this tool instead of trogonai.
    ///
    /// Only the tool knows: a server-side web search and a local one advertise the same way and
    /// differ entirely in who executes the call. It matters to the advertisement because the runtime
    /// never sees the arguments of a provider-executed call, so there is no later point at
    /// which a person could be asked about one.
    fn is_provider_executed(&self) -> bool {
        false
    }

    /// Whether a group of this tool's calls may be run alongside each other.
    ///
    /// Saying yes is a claim about more than reading: a call that runs beside others cannot ask
    /// a person anything, cannot depend on what a call beside it did, and cannot come back with
    /// a side effect for the turn to apply.
    fn runs_in_parallel(&self) -> bool {
        false
    }

    /// Maximum simultaneous calls in a group containing this tool.
    fn parallel_capacity(&self) -> crate::ToolConcurrencyCapacity {
        crate::ToolConcurrencyCapacity::default()
    }

    /// Execution declarations for embedding-owned tools, when applicable.
    fn host_execution_policy(&self) -> Option<crate::HostToolExecutionPolicy> {
        None
    }

    /// Whether the model is told this tool exists.
    ///
    /// Separate from [`Tool::is_available`], which asks whether the tool could
    /// run here. `writeBuiltinTool` skips `vision` unconditionally: it is
    /// dispatched, and dispatching it is how images reach the model, but the
    /// model is never invited to call it. That is a property of the tool, so it
    /// is answered by the tool rather than by a name the advertiser has to know.
    fn is_advertised(&self) -> bool {
        true
    }

    /// Prose that goes in the prompt alongside the advertised tool list.
    fn guidance(&self) -> Option<&str> {
        None
    }

    /// What asking a person about one of this tool's calls is allowed to mean.
    ///
    /// Two tools in the whole registry answer anything but the default, which is why it is a
    /// defaulted method rather than something every tool has to state.
    fn approval_policy(&self) -> ApprovalPolicy {
        ApprovalPolicy::Standard
    }

    /// Whether a person has to settle a call to this tool, harmless or not.
    ///
    /// Risk describes what a call does; this says whether doing it is the person's decision to
    /// make.
    fn requires_approval(&self) -> bool {
        false
    }

    /// What a failure this tool reported says about itself, beyond why.
    fn failure_detail(&self, body: &str) -> Option<String> {
        let _ = body;
        None
    }

    /// Whether these arguments spend the authority to run a command.
    ///
    /// `executor_kind == .run_command` is a tool whose every call is a command;
    /// `captured_command_action` names the one argument value that turns a tool with several
    /// actions into one. Both answer the same question, so the tool answers it once with the
    /// arguments in hand: the terminal tool runs a command when asked to `exec` and manages a
    /// session otherwise, and only it knows which of its actions is which.
    ///
    /// A call that says yes is judged as `run_command` rather than under this
    /// tool's own name, because the authority it spends is the shell's.
    fn uses_command_authority(&self, arguments: &serde_json::Value) -> bool {
        let _ = arguments;
        false
    }

    /// Whether the shell requests its active session facts and a private
    /// directory for recoverable command output. The host decides whether to grant them.
    fn uses_shell_session(&self) -> bool {
        false
    }

    /// Which machine this tool's captured commands run on.
    ///
    /// A property of the tool rather than of the call: a tool that runs its commands in a
    /// stripped environment fixed at the workspace root does so whatever profile or directory a
    /// caller asks for, and asking is how the command context knows to ignore both.
    fn captured_command_host(&self) -> CapturedCommandHost {
        CapturedCommandHost::Native
    }

    /// Whether this one call observes without changing anything.
    ///
    /// All three steps are the tool reading its own arguments, so they are one question here,
    /// and a tool that cannot decode them answers no.
    ///
    /// The default is `false` rather than [`ToolRisk::is_auto_approvable`], even for a tool
    /// whose spec says it only reads.
    fn call_reads_only(&self, arguments: &serde_json::Value) -> bool {
        let _ = arguments;
        false
    }

    /// The directory this call would bring into existence, when that is all it
    /// does.
    ///
    /// Which argument names the directory is the tool's own business, so the tool answers
    /// rather than the ladder guessing at a field called `path`.
    ///
    /// The path is returned as the model wrote it, not as it resolves. Deciding
    /// where it lands is a walk through the filesystem, and a tool describing
    /// one of its calls does not do walks.
    fn created_directory(&self, arguments: &serde_json::Value) -> Option<String> {
        let _ = arguments;
        None
    }

    /// What kind of entries a call to this tool names.
    ///
    /// Something has to answer it: a turn gathers context for the entries a call is about, and
    /// it can only know which of them it already carries if it knows what they are. The
    /// executor kind is gone here, so the tool answers, which is where the answer was always
    /// coming from: only `list_files` knows that its `path` is the directory it lists, and only
    /// `read_file` knows that its `path` is a file it opens.
    fn target_entries(&self) -> TargetEntries {
        TargetEntries::Untracked
    }

    /// How a surface describes this tool, before any particular call is in hand.
    ///
    /// Mirrors `staticPresentation`, which reads the five presentation fields off
    /// the tool descriptor. The default is the descriptor's own defaults.
    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Read)
    }

    /// How a surface describes one call, with its arguments parsed.
    ///
    /// A tool that does not override this is a tool whose `presentation_fn` was null, so the
    /// two shapes carry the same three outcomes with one fewer level of optionality.
    fn presentation_for(&self, arguments: &serde_json::Value) -> CallPresentation {
        let _ = arguments;
        self.presentation()
    }
}

#[cfg(test)]
mod tests;
