//! What a caller hands the MCP tool runtime, and what comes back.
//!
//! The authority is the part worth reading twice. [`Access`] is checked twice
//! against two different things: the [`View`] captured when the call was
//! admitted, and the live view resolved again before the call commits. Both
//! checks compare the runtime generation, so a runtime that was replaced
//! between admission and commit fails the check rather than silently answering
//! from a stale catalog.

use std::sync::atomic::AtomicBool;

use trogonai_harness_host::{CancelToken, SearchDetail};
use trogonai_harness_types::{McpToolBinding, ToolImage};

use crate::access_policy::View;
use crate::call_result::{CallResult, InputOrigin, InputRequired, LegacyUrlAcceptTransition, LegacyUrlCompletionSink};
use crate::elicitation;

pub use crate::contract::{Progress, ProgressSink};

/// What reaching past this contract can fail with.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RuntimeError {
    /// It was tried and it failed.
    #[error("{message}")]
    Failed {
        /// What went wrong, as the person reads it.
        message: String,
    },
}

impl RuntimeError {
    /// Records a failure with the message a person should read.
    #[must_use]
    pub fn failed(message: impl Into<String>) -> Self {
        Self::Failed {
            message: message.into(),
        }
    }
}

/// The MCP authority a caller holds right now, resolved fresh.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedLiveView {
    /// Generation of the MCP-specific immutable view.
    pub authority_generation: u64,
    /// What the caller can see.
    pub view: View,
    /// Full child authority generation, for the precommit check on a final
    /// action.
    pub action_authority_generation: u64,
}

/// Resolves a caller's live MCP authority at the moment a call needs it.
#[async_trait::async_trait(?Send)]
pub trait LiveViewProvider {
    /// Reads the authority as it stands now.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError`] when the authority cannot be resolved at all;
    /// a caller who has lost their authority resolves to an empty view rather
    /// than to an error.
    async fn resolve(&self) -> Result<ResolvedLiveView, RuntimeError>;
}

/// A caller whose authority is limited to one captured view.
#[derive(Clone, Copy)]
pub struct ScopedAccess<'access> {
    /// What the caller could see when the call was admitted.
    pub captured: &'access View,
    /// The authority generation that admitted the call.
    pub admission_authority_generation: u64,
    /// Where the same authority can be read again before the call commits.
    pub live: &'access dyn LiveViewProvider,
    /// Full child authority generation, for the precommit check on a final
    /// action.
    pub action_authority_generation: u64,
}

impl std::fmt::Debug for ScopedAccess<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ScopedAccess")
            .field("captured", &self.captured)
            .field("admission_authority_generation", &self.admission_authority_generation)
            .field("action_authority_generation", &self.action_authority_generation)
            .finish_non_exhaustive()
    }
}

/// How much of the MCP surface one call is allowed to reach.
///
/// There is deliberately no `Default`. Here a caller has to say which of the three it means,
/// and the compiler is what enforces that at each construction.
#[derive(Clone, Copy, Debug)]
pub enum Access<'access> {
    /// Everything the runtime has.
    Unrestricted,
    /// Nothing at all.
    Disabled,
    /// Only what one captured view holds.
    Scoped(ScopedAccess<'access>),
}

impl Access<'_> {
    /// Reports whether the non-tool features of the server called `name` are
    /// within reach.
    #[must_use]
    pub fn allows_feature_server(&self, runtime_generation: u64, name: &str) -> bool {
        match self {
            Self::Unrestricted => true,
            Self::Disabled => false,
            Self::Scoped(scope) => {
                scope.captured.runtime_generation == runtime_generation
                    && scope.captured.features_visible
                    && scope.captured.server(name).is_some()
            }
        }
    }
}

/// Where a call that was interrupted by a question picks back up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Continuation<'call> {
    /// The answers, as the JSON the server asked for.
    pub input_responses_json: &'call str,
    /// Whatever the runtime stashed alongside the question.
    pub request_state_json: Option<&'call str>,
}

/// How a run of questions ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ContinuationTerminal {
    /// Every question was answered.
    Completed,
    /// The call went away before they were.
    Abandoned,
}

/// The generations one input request was issued against.
///
/// A response that comes back after any of them has moved belongs to a call
/// that no longer exists, and is dropped rather than applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct InputIdentityWitness {
    /// Bumped whenever the runtime itself is replaced.
    pub runtime_generation: u64,
    /// Bumped whenever the connection is replaced.
    pub connection_generation: u64,
    /// Bumped whenever the client is replaced.
    pub client_generation: u64,
    /// Bumped whenever the tool catalog is replaced.
    pub catalog_generation: u64,
    /// Bumped whenever the credentials are replaced.
    pub auth_generation: u64,
}

/// What a live MCP runtime offers an [`InputResponder`] beyond what it is
/// handed directly in an [`InputOrigin`] and an [`InputRequired`].
///
/// A caller with no live runtime to ask - a session running no MCP servers, or a responder
/// built before one exists - passes `None` wherever this trait is asked for.
pub trait ElicitationRuntime {
    /// The named server's current identity, for judging whether an answer
    /// still matches the world its question was asked in.
    fn input_identity_witness(&self, server_name: &str) -> Option<InputIdentityWitness>;

    /// Tells the runtime a legacy URL question went out, in case it already
    /// knows the answer.
    fn reconcile_legacy_url_completion(
        &self,
        origin: &InputOrigin<'_>,
        source_id: &str,
        sink: &dyn LegacyUrlCompletionSink,
    ) {
        let _ = (origin, source_id, sink);
    }

    /// Records that the person agreed to open a legacy URL question's link.
    fn accept_legacy_url_completion(
        &self,
        origin: &InputOrigin<'_>,
        acp_id: &str,
        sink: &dyn LegacyUrlCompletionSink,
    ) -> Option<LegacyUrlAcceptTransition>;
}

/// Answers the questions a server asks in the middle of a call.
#[async_trait::async_trait(?Send)]
pub trait InputResponder {
    /// What kinds of question this responder can put to a person.
    fn capabilities(&self) -> elicitation::Capabilities {
        elicitation::Capabilities::default()
    }

    /// Whether a legacy URL interaction is finished by hand rather than by the
    /// server saying so.
    fn legacy_url_manual_completion(&self) -> bool {
        false
    }

    /// Puts one request to whoever can answer it, and returns their answer as
    /// the JSON the server asked for.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError`] when the question could not be put or the
    /// answer could not be collected.
    async fn respond(&self, origin: &InputOrigin<'_>, request: &InputRequired) -> Result<String, RuntimeError>;

    /// Reports how a run of questions ended.
    ///
    /// The default does nothing, matching a responder that does not care.
    fn continuation_terminal(&self, origin: &InputOrigin<'_>, terminal: ContinuationTerminal) {
        let _ = (origin, terminal);
    }
}

/// Told when a call's request leaves for the server.
pub trait RequestObserver {
    /// The JSON-RPC id the `tools/call` request was sent under.
    fn sent(&self, request_id: u64);
}

/// Everything one dynamic tool call is allowed to reach.
#[derive(Clone, Copy)]
pub struct CallOptions<'call> {
    /// Set when whoever started the call wants it stopped.
    pub cancel_flag: Option<&'call AtomicBool>,
    /// Where progress reports go.
    pub progress: Option<&'call dyn ProgressSink>,
    /// Who answers a question the server asks mid-call.
    pub input_responder: Option<&'call dyn InputResponder>,
    /// Where a call interrupted by a question picks back up.
    pub continuation: Option<Continuation<'call>>,
    /// How much of the MCP surface the call may reach.
    pub access: Access<'call>,
    /// Told the request id the call is sent under.
    pub requests: Option<&'call dyn RequestObserver>,
    /// What the request's `_meta` says about the tool call that sent it.
    pub meta: CallMeta<'call>,
}

/// What a `tools/call` request's `_meta` says about the tool call that sent it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CallMeta<'call> {
    /// The calling tool call's W3C `traceparent`, when the turn reports
    /// telemetry. Sent as `_meta.traceparent` (MCP SEP-414), so a traced
    /// server's spans join the turn's trace.
    pub traceparent: Option<&'call str>,
    /// The same for every attempt of one tool call, including an explicit
    /// rerun after a restart, and different for every other call. Sent as
    /// `_meta["live.trogon/idempotencyKey"]`, so a server that deduplicates
    /// can answer a repeated call with its first result instead of acting
    /// twice. MCP has no standard field for it yet.
    pub idempotency_key: Option<&'call str>,
}

impl std::fmt::Debug for CallOptions<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CallOptions")
            .field("continuation", &self.continuation)
            .field("access", &self.access)
            .finish_non_exhaustive()
    }
}

/// A non-tool thing a caller can ask an MCP server for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FeatureAction {
    /// Every resource the server publishes.
    ResourceList,
    /// Every resource template the server publishes.
    ResourceTemplates,
    /// The contents of one resource.
    ResourceRead,
    /// Every prompt the server publishes.
    PromptList,
    /// One prompt, rendered with arguments.
    PromptGet,
    /// The values one prompt argument could take.
    PromptComplete,
    /// The values one resource template variable could take.
    ResourceComplete,
}

impl FeatureAction {
    /// The wire name of this action.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ResourceList => "resource_list",
            Self::ResourceTemplates => "resource_templates",
            Self::ResourceRead => "resource_read",
            Self::PromptList => "prompt_list",
            Self::PromptGet => "prompt_get",
            Self::PromptComplete => "prompt_complete",
            Self::ResourceComplete => "resource_complete",
        }
    }
}

/// One argument already settled, given as context for completing another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FeatureArgument<'argument> {
    /// What the argument is called.
    pub name: &'argument str,
    /// What it has been set to.
    pub value: &'argument str,
}

/// One request for a non-tool feature of one server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FeatureRequest<'request> {
    /// What is being asked for.
    pub action: FeatureAction,
    /// Which server is being asked.
    pub server_name: &'request str,
    /// The resource URI or prompt name the action is about.
    pub identity: &'request str,
    /// The argument being completed, for a completion action.
    pub argument_name: &'request str,
    /// What has been typed so far, for a completion action.
    pub value: &'request str,
    /// The arguments to render a prompt with, as a JSON object.
    pub arguments_json: &'request str,
    /// The arguments already settled, for a completion action.
    pub context_arguments: &'request [FeatureArgument<'request>],
}

impl<'request> FeatureRequest<'request> {
    /// A request that names only what it wants and who from.
    #[must_use]
    pub const fn new(action: FeatureAction, server_name: &'request str) -> Self {
        Self {
            action,
            server_name,
            identity: "",
            argument_name: "",
            value: "",
            arguments_json: "{}",
            context_arguments: &[],
        }
    }
}

/// Everything one feature call is allowed to reach.
#[derive(Clone, Copy)]
pub struct FeatureCallOptions<'call> {
    /// Set when whoever started the call wants it stopped.
    pub cancel_flag: Option<&'call AtomicBool>,
    /// Who answers a question the server asks mid-call.
    pub input_responder: Option<&'call dyn InputResponder>,
    /// How much of the answer the model is allowed to be shown.
    pub output_limit_bytes: usize,
    /// How much of the MCP surface the call may reach.
    pub access: Access<'call>,
}

impl FeatureCallOptions<'_> {
    /// Options that reach everything and cap the answer at `output_limit_bytes`.
    #[must_use]
    pub const fn new(output_limit_bytes: usize) -> Self {
        Self {
            cancel_flag: None,
            input_responder: None,
            output_limit_bytes,
            access: Access::Unrestricted,
        }
    }
}

impl std::fmt::Debug for FeatureCallOptions<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FeatureCallOptions")
            .field("output_limit_bytes", &self.output_limit_bytes)
            .field("access", &self.access)
            .finish_non_exhaustive()
    }
}

/// What one feature call came back as.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FeatureResult {
    /// What the model gets to read.
    pub model_output: String,
    /// Images delivered beside the text.
    pub images: Vec<ToolImage>,
}

impl FeatureResult {
    /// Takes the text, leaving the result behind.
    #[must_use]
    pub fn into_model_output(self) -> String {
        self.model_output
    }
}

/// Whether a set of arguments would be accepted by the tool they name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ValidationResult {
    /// The call would go through.
    Valid,
    /// It would not, for the reason given.
    Invalid(String),
    /// There is no such tool to validate against.
    NotAvailable,
}

/// One tool a search selected for the model to read the schema of next.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SelectedTool {
    /// The name the model should call.
    pub name: String,
    /// The schema as JSON.
    pub schema_json: String,
    /// Which catalog publication the schema came from, when the runtime vouched
    /// for one.
    pub mcp_binding: Option<McpToolBinding>,
}

/// The MCP tools a turn offers from its first request, and whether they are all of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpfrontTools {
    /// The tools offered, selected, in catalog order.
    pub tools: Vec<SelectedTool>,
    /// Every tool search could find is in [`Self::tools`]: no server was over budget, still
    /// connecting, failed or unreadable. Only then can a turn leave search out. The default,
    /// for a catalog that could not be read, is `false`, so search stays.
    pub complete: bool,
}

/// Whether a tool definition the caller already holds is still the one live.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DefinitionSnapshot {
    /// The binding the caller named is still current.
    Current,
    /// The tool cannot be read right now.
    Unavailable,
    /// A fresh definition, because the catalog moved on.
    Updated(SelectedTool),
}

/// What a search over the dynamic tool catalog came back as.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SearchResult {
    /// What the model gets to read.
    pub model_output: String,
    /// What the person should be told alongside it, when anything.
    pub notice: Option<String>,
    /// Tools the search selected for schema advertisement on the next step.
    pub selected_tools: Vec<SelectedTool>,
}

/// What asking for one dynamic tool's schema came back as.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ToolSchemaResult {
    /// The tool is now advertised to the model.
    Selected(SchemaPayload),
    /// It is not, and the payload says why.
    Rejected(SchemaPayload),
}

impl ToolSchemaResult {
    /// What came back, whichever way it went.
    #[must_use]
    pub const fn payload(&self) -> &SchemaPayload {
        match self {
            Self::Selected(payload) | Self::Rejected(payload) => payload,
        }
    }
}

/// The text one schema request produced.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct SchemaPayload {
    /// What the model gets to read.
    pub model_output: String,
    /// What the person should be told alongside it, when anything.
    pub notice: Option<String>,
    /// Which catalog the schema was read out of, when the runtime vouched for one.
    ///
    /// Left `None` by the projection, which reads a server's published tools and
    /// has no epochs of its own to name; the runtime that owns those epochs
    /// stamps it on the way out, so a selection the model acts on next step can
    /// be checked against the advertisement it came from.
    pub binding: Option<McpToolBinding>,
}

/// What one call for a server's resources or prompts could not do.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FeatureCallError {
    /// The server wants an answer this turn has no way to give it.
    ///
    /// They are one state because nothing downstream ever tells them apart.
    #[error("McpInputRequired")]
    InputRequired,
    /// Anything else, under the name the runtime gave it.
    #[error("{message}")]
    Failed {
        /// What went wrong, as the shared error table reads it.
        message: String,
    },
}

impl FeatureCallError {
    /// Records a failure under the name the runtime gave it.
    #[must_use]
    pub fn failed(message: impl Into<String>) -> Self {
        Self::Failed {
            message: message.into(),
        }
    }
}

/// Asks a server for one of the things it publishes besides tools.
pub trait McpFeatureCaller {
    /// Makes the request.
    ///
    /// # Errors
    ///
    /// Returns [`FeatureCallError`] when the server would not or could not
    /// answer.
    fn call(&self, request: FeatureRequest<'_>) -> Result<FeatureResult, FeatureCallError>;
}

/// Runs one dynamic MCP tool that has been selected for this model step.
#[async_trait::async_trait(?Send)]
pub trait DynamicToolCaller {
    /// Calls the tool named `name` with `arguments_json` as its arguments, or
    /// answers `None` when the runtime has no such tool to call.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError`] when the call could not be made at all.
    async fn call(&self, name: &str, arguments_json: &str) -> Result<Option<CallResult>, RuntimeError>;

    /// Calls a tool with explicit captured authority and live precommit checks.
    ///
    /// # Errors
    ///
    /// Scoped access fails closed unless this caller forwards it to its runtime.
    async fn call_with_access(
        &self,
        name: &str,
        arguments_json: &str,
        access: Access<'_>,
    ) -> Result<Option<CallResult>, RuntimeError> {
        match access {
            Access::Unrestricted => self.call(name, arguments_json).await,
            Access::Disabled | Access::Scoped(_) => Err(RuntimeError::failed("McpAccessDenied")),
        }
    }

    /// [`Self::call_with_access`], with what the request's `_meta` says
    /// about the calling tool call.
    ///
    /// A caller that cannot put it on the wire makes the call without it: a
    /// server outside the trace, or one that does not deduplicate, still
    /// answers.
    ///
    /// # Errors
    ///
    /// As [`Self::call_with_access`].
    async fn call_with_meta(
        &self,
        name: &str,
        arguments_json: &str,
        access: Access<'_>,
        meta: CallMeta<'_>,
    ) -> Result<Option<CallResult>, RuntimeError> {
        let _ = meta;
        self.call_with_access(name, arguments_json, access).await
    }
}

/// How a metatool handles cancellation of a catalogue read it has started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CatalogReadCancellation {
    /// Keep polling the started read until it settles before returning cancellation.
    #[default]
    SettleStarted,
    /// Drop a cancelled read immediately, preserving retained catalogue state.
    ///
    /// Implementors must ensure dropping either catalogue read at any suspension
    /// point releases pending read resources and leaves retained state usable by
    /// another read. Independently admitted watches must remain owned.
    DropSafe,
}

/// Reads the dynamic MCP tool catalogue on behalf of the two meta-tools.
#[async_trait::async_trait(?Send)]
pub trait DynamicToolCatalog {
    /// The cancellation boundary for this implementation's metadata reads.
    ///
    /// Existing implementations retain started settlement unless they explicitly
    /// guarantee that abandoning both read futures preserves their retained state.
    fn read_cancellation(&self) -> CatalogReadCancellation {
        CatalogReadCancellation::SettleStarted
    }

    /// Searches the catalogue for `query`, returning at most `limit` matches, or
    /// as many as the catalogue judges right when `limit` is zero.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError`] when the catalogue cannot be read at all.
    async fn search(
        &self,
        query: &str,
        limit: usize,
        access: Access<'_>,
        cancel: Option<&CancelToken>,
    ) -> Result<SearchResult, RuntimeError>;

    /// Loads the schema of the tool called `name`, or `None` when no tool by
    /// that name is within reach.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError`] when the catalogue cannot be read at all.
    async fn schema_for(
        &self,
        name: &str,
        access: Access<'_>,
        cancel: Option<&CancelToken>,
    ) -> Result<Option<ToolSchemaResult>, RuntimeError>;

    /// The reachable tools `name` most resembles, best first, for a caller
    /// that asked for a tool by a name nothing has.
    ///
    /// Nothing named here is selected for the model. A catalogue with no
    /// directory to look in names nothing.
    async fn nearest(&self, name: &str, access: Access<'_>) -> Vec<String> {
        let _ = (name, access);
        Vec::new()
    }
}

/// The reachable tools in `directory` that `name` most resembles, best first.
///
/// A guess is usually the right words joined the wrong way, often a tool's
/// name without its `mcp_<server>_` prefix, so it is searched for as words.
/// The directory answers within `access` and selects nothing, so this names
/// nothing a search would not, and costs the model's context nothing.
pub async fn nearest_tools(directory: &dyn DynamicToolDirectory, name: &str, access: Access<'_>) -> Vec<String> {
    // Every tool's name starts with `mcp`, so that word tells none apart.
    // A query with no words, or too long to prepare, matches everything.
    let words = name
        .strip_prefix("mcp")
        .unwrap_or(name)
        .trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
    if words.is_empty() || words.len() > constants::LONGEST_GUESS_BYTES {
        return Vec::new();
    }
    let search = DirectorySearch {
        text: words,
        server: None,
        limit: constants::NEAREST_TOOLS,
        detail: SearchDetail::Name,
    };
    let found = directory.search(search, access).await.unwrap_or_default();
    found.into_iter().map(|tool| tool.name).collect()
}

/// One MCP server, as a program browsing the catalogue sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryServer {
    /// The server's configured name.
    pub server: String,
    /// The first line of what the server says about itself, when it said
    /// anything.
    pub description: Option<String>,
    /// How many of its tools this caller may reach.
    pub tools: usize,
}

/// One MCP tool, as a program browsing the catalogue sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryTool {
    /// The name a program calls it by.
    pub name: String,
    /// The server that publishes it.
    pub server: String,
    /// What the tool says it does.
    pub description: String,
    /// The schema its arguments must satisfy, as JSON, when it was asked for.
    pub input_schema_json: Option<String>,
}

/// What a program is looking for in the catalogue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirectorySearch<'query> {
    /// The words to match.
    pub text: &'query str,
    /// When set, only this server's tools are considered.
    pub server: Option<&'query str>,
    /// How many matches to return. Zero means the default.
    pub limit: usize,
    /// How much each match says; only [`SearchDetail::Schema`] carries input
    /// schemas.
    pub detail: SearchDetail,
}

/// Reads the dynamic MCP tool catalogue as data, for a program rather than the
/// model.
///
/// Unlike [`DynamicToolCatalog`], nothing read here is selected for the
/// model: a tool a program looks up is not advertised on the next step, so
/// browsing the catalogue costs the model's context nothing. Every answer is
/// held to `access`, and a tool policy has revoked is never listed.
#[async_trait::async_trait(?Send)]
pub trait DynamicToolDirectory {
    /// The servers this caller can reach, with how many tools each offers.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError`] when the catalogue cannot be read at all.
    async fn servers(&self, access: Access<'_>) -> Result<Vec<DirectoryServer>, RuntimeError>;

    /// The tools that answer `search`, best match first.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError`] when the catalogue cannot be read at all.
    async fn search(&self, search: DirectorySearch<'_>, access: Access<'_>)
    -> Result<Vec<DirectoryTool>, RuntimeError>;

    /// The tool called `name` with its input schema, or `None` when no tool by
    /// that name is within reach.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError`] when the catalogue cannot be read at all.
    async fn describe(&self, name: &str, access: Access<'_>) -> Result<Option<DirectoryTool>, RuntimeError>;
}

/// Asks the runtime what it knows about a dynamic tool before anyone calls it.
#[async_trait::async_trait(?Send)]
pub trait DynamicToolAdmission {
    /// Reports whether the runtime holds a tool called `name` within `access`.
    async fn has(&self, name: &str, access: Access<'_>) -> bool;

    /// Checks `arguments_json` against what the tool called `name` accepts.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError`] when the runtime could not be asked at all.
    async fn validate(
        &self,
        name: &str,
        arguments_json: &str,
        access: Access<'_>,
    ) -> Result<ValidationResult, RuntimeError>;
}

/// What one caller can reach the dynamic MCP tool runtime with.
///
/// Here each seam is its own optional borrow, so a host that answers two of the four hands the
/// same value in twice and a seam that is present is one that can be called.
#[derive(Clone, Copy)]
pub struct RuntimeCapabilities<'runtime> {
    /// Answers what the runtime holds, when there is a runtime to ask.
    pub admission: Option<&'runtime dyn DynamicToolAdmission>,
    /// Runs a selected tool, when there is something to run it with.
    pub caller: Option<&'runtime dyn DynamicToolCaller>,
    /// Reads the catalogue, when it can be read.
    pub catalog: Option<&'runtime dyn DynamicToolCatalog>,
    /// How much of that surface this caller may reach.
    pub access: Access<'runtime>,
}

impl std::fmt::Debug for RuntimeCapabilities<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RuntimeCapabilities")
            .field("admission", &self.admission.is_some())
            .field("caller", &self.caller.is_some())
            .field("catalog", &self.catalog.is_some())
            .field("access", &self.access)
            .finish()
    }
}

/// Everything the admission path needs to decide about one tool name.
#[derive(Clone, Copy, Debug)]
pub struct DynamicToolAvailability<'runtime> {
    /// Whether a registered tool already answers to the name being asked about.
    pub is_registered_tool: bool,
    /// The dynamic tool names advertised to the model for this step.
    pub advertised: &'runtime [&'runtime str],
    /// What the runtime can be reached with.
    pub runtime: RuntimeCapabilities<'runtime>,
}

impl DynamicToolAvailability<'_> {
    /// Reports whether `name` is a dynamic MCP tool this caller may run now.
    ///
    /// A name a registered tool owns is never dynamic, however the runtime
    /// answers about it: the registered tool is the one that runs.
    #[must_use]
    pub async fn is_available(&self, name: &str) -> bool {
        if self.is_registered_tool {
            return false;
        }
        if !is_advertised_dynamic_tool_name(self.advertised, name) {
            return false;
        }
        match self.runtime.admission {
            Some(admission) => admission.has(name, self.runtime.access).await,
            None => false,
        }
    }

    /// Checks `arguments_json` against the dynamic tool called `name`.
    ///
    /// Answers [`ValidationResult::NotAvailable`] rather than an error when a
    /// registered tool owns the name or when there is no runtime to ask, which
    /// is what tells admission to carry on rather than to refuse the call. It
    /// does not consult the advertised names: a tool the runtime will validate
    /// is one the runtime knows, whether or not this step advertised it.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError`] when the runtime was asked and could not answer.
    pub async fn validate(&self, name: &str, arguments_json: &str) -> Result<ValidationResult, RuntimeError> {
        if self.is_registered_tool {
            return Ok(ValidationResult::NotAvailable);
        }
        let Some(admission) = self.runtime.admission else {
            return Ok(ValidationResult::NotAvailable);
        };
        admission.validate(name, arguments_json, self.runtime.access).await
    }
}

/// Reports whether `name` is one of the dynamic tools advertised to the model.
#[must_use]
pub fn is_advertised_dynamic_tool_name(advertised: &[&str], name: &str) -> bool {
    advertised.contains(&name)
}

/// What the model is told when it calls a dynamic tool it never selected.
#[must_use]
pub fn not_selected_output(name: &str) -> String {
    format!(
        "Dynamic MCP tool not selected for this model step: {name}. Use mcp_search_tools and mcp_select_tool first; the selected tool can be called on the next model step after its schema is advertised."
    )
}

/// What the model is told when the tool it was shown no longer matches what the
/// server publishes under that name.
#[must_use]
pub fn stale_definition_output(name: &str) -> String {
    format!(
        "MCP tool definition changed or removed since it was advertised: {name}. Nothing was executed. Use capability_search and mcp_select_tool to load the current definition before calling it again."
    )
}

/// Limits on answering a request for a tool name nothing is registered under.
pub mod constants;

#[cfg(test)]
mod tests;
