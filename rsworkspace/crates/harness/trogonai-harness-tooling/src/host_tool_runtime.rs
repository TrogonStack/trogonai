//! Host-provided tools parsed from a JSON manifest.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_contracts::{
    AdmittedToolInvocation, ApprovalPolicy, CallPresentation, DynamicFunctionTool, FileMutationTool,
    HostToolConcurrency, HostToolEffect, HostToolExecutionPolicy, HostToolReplayPolicy, MutationInput, ObservedEntry,
    PermissionTarget, TargetEntries, TargetEntryKind, Tool, ToolConcurrencyCapacity, ToolContext, ToolError,
    ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_types::{SessionId, ToolActivityKind, ToolCallId, ToolName, TurnId};

/// The builtin file change a host tool declares it performs.
///
/// A host tool takes on the builtin mutation contract only by declaring it
/// here. Its name never does: a host tool called `write_file` that declares
/// nothing is an ordinary host tool with its own schema and permissions.
pub use trogonai_harness_contracts::FileChangeKind as HostFileMutation;

mod constants;
pub use constants::{MAX_DESCRIPTION_BYTES, MAX_NAME_BYTES, MAX_RETAINED_HOST_CALLS, MAX_SCHEMA_BYTES};

use crate::argument_mapping::ArgumentMapping;
#[cfg(test)]
use crate::limits::OutputLimit;
use crate::modes::ReadOnlyTools;
use crate::read_access::ReadRootAuthorization;
use crate::registry::{Registry, RegistryError};

/// Why a host tool manifest could not be parsed.
#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    /// The manifest was not a JSON array of tool objects.
    #[error("invalid host tool manifest")]
    InvalidHostTool,
    /// A tool name was empty, too long, or used forbidden characters.
    #[error("invalid host tool name")]
    InvalidHostToolName,
    /// Two tools claimed the same name.
    #[error("duplicate host tool name")]
    DuplicateHostToolName,
    /// A description exceeded the byte limit.
    #[error("host tool description too large")]
    HostToolDescriptionTooLarge,
    /// A schema exceeded the byte limit.
    #[error("host tool schema too large")]
    HostToolSchemaTooLarge,
    /// The embed host requested behavior this broker cannot enforce safely.
    #[error("unsupported host tool behavior")]
    UnsupportedHostToolBehavior,
}

/// One host-authored descriptor after crossing a typed embedding boundary.
#[derive(Debug, Clone)]
pub struct HostToolDefinition {
    /// Provider-facing identity and schema plus permission classification.
    pub spec: ToolSpec,
    /// How an approval may be settled.
    pub approval_policy: ApprovalPolicy,
    /// Whether every call must pass interactive or rule-based approval.
    pub requires_approval: bool,
    /// Whether this host can currently execute the tool.
    pub available: bool,
    /// Whether the provider executes the call instead of the embed host.
    pub provider_executed: bool,
    /// Legacy parallel flag. True remains unsupported; use the typed execution policy.
    pub runs_in_parallel: bool,
    /// Explicit execution contract. Legacy descriptors remain conservative.
    pub execution_policy: HostToolExecutionPolicy,
    /// Whether the model is offered the tool through the ordinary registry.
    pub advertised: bool,
    /// Optional prompt guidance kept beside the advertised schema.
    pub guidance: Option<String>,
    /// Static surface presentation.
    pub presentation: CallPresentation,
    /// The builtin file change the tool declares, if any.
    pub file_mutation: Option<HostFileMutation>,
    /// How a call in the shape the model is offered becomes one in the shape
    /// the executor takes. The default changes nothing.
    pub arguments: ArgumentMapping,
}

impl HostToolDefinition {
    fn legacy(spec: ToolSpec) -> Self {
        Self {
            spec,
            approval_policy: ApprovalPolicy::Standard,
            requires_approval: true,
            available: true,
            provider_executed: false,
            runs_in_parallel: false,
            execution_policy: HostToolExecutionPolicy::default(),
            advertised: false,
            guidance: None,
            presentation: CallPresentation::new(ToolActivityKind::Command),
            file_mutation: None,
            arguments: ArgumentMapping::default(),
        }
    }

    fn hosted(mut spec: ToolSpec, execution_policy: HostToolExecutionPolicy) -> Self {
        if execution_policy.effect() == HostToolEffect::ReadOnly {
            spec.risk = ToolRisk::ReadOnly;
        }
        Self {
            execution_policy,
            ..Self::legacy(spec)
        }
    }
}

/// Executes one host tool call on the embedding side.
#[derive(Clone, Debug)]
pub struct HostToolInvocation {
    /// Session that owns the call.
    pub session_id: SessionId,
    /// Turn that admitted the call.
    pub turn_id: TurnId,
    /// Provider-assigned call identity.
    pub call_id: ToolCallId,
    /// Validated tool identity.
    pub name: ToolName,
    /// Serialized arguments after schema validation.
    pub arguments_json: String,
    /// Opaque workspace identities in precedence order.
    pub workspace_ids: Vec<String>,
    /// Exact input bytes admitted for this crossing.
    pub input_bytes: std::num::NonZeroU64,
    /// Maximum result bytes the caller accepts.
    pub max_result_bytes: std::num::NonZeroU64,
    /// Host-clock deadline when one was admitted.
    pub deadline: Option<trogonai_harness_contracts::ToolDeadline>,
    /// Shared cancellation for this active turn.
    pub cancel: trogonai_harness_host::CancelToken,
    /// Whether identical admitted input is safe to execute again.
    pub replay_policy: HostToolReplayPolicy,
    /// The one path outside the workspace this call may read, as permission
    /// policy judged it: the canonical path, the identity held when it was
    /// judged, and the open resource both were read from.
    ///
    /// Present only for an unattended read-only tool whose path target landed
    /// outside the workspace, and only once the live gate allowed that held
    /// target. The executor reads exactly this held file or directory for the
    /// call; it never resolves the path argument, or the canonical path, again.
    pub approved_read: Option<trogonai_harness_contracts::permission::ApprovedReadTarget>,
    /// The home directory the call carried, if the host knows one.
    ///
    /// A host that searches for the call reads the user's git config under it,
    /// where `core.excludesFile` usually lives, so a file ignored globally is
    /// left out as the native search tools leave it out. A label for finding
    /// that config, never authority to read anything else.
    pub home: Option<std::path::PathBuf>,
    /// The live permission gate, lent for the files a host search opens.
    ///
    /// The gate admitted the call by the root it names; a rule can still deny
    /// a file below that root. A host that walks the root asks this judge
    /// about each file before reading it, as the native search asks the gate.
    /// `None` when the caller supplied no gate, as a trusted direct call does.
    pub read_judge: Option<crate::search_read_judge::SearchReadJudge>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct InvocationKey {
    session: SessionId,
    turn: TurnId,
    call: ToolCallId,
}

struct StartedCall {
    name: ToolName,
    input: trogonai_harness_types::ContentHash,
    active: bool,
}

struct SessionReplayLedger {
    turn: TurnId,
    calls: HashMap<ToolCallId, StartedCall>,
}

impl SessionReplayLedger {
    fn for_turn(turn: TurnId) -> Self {
        Self {
            turn,
            calls: HashMap::new(),
        }
    }

    fn advance_to(&mut self, turn: TurnId) -> Result<(), ToolError> {
        if turn < self.turn {
            return Err(ToolError::Denied(
                "host call belongs to a retired turn; inspect its effects before requesting a new call".into(),
            ));
        }
        if turn > self.turn {
            if self.calls.values().any(|call| call.active) {
                return Err(ToolError::Denied(
                    "host calls from the previous turn are still active".into(),
                ));
            }
            self.calls.clear();
            self.turn = turn;
        }
        Ok(())
    }
}

type ReplayLedger = Arc<Mutex<HashMap<SessionId, SessionReplayLedger>>>;

struct ActiveHostCall {
    ledger: ReplayLedger,
    key: InvocationKey,
}

impl ActiveHostCall {
    fn claim(
        ledger: &ReplayLedger,
        key: InvocationKey,
        name: &ToolName,
        arguments: &str,
        replay: HostToolReplayPolicy,
    ) -> Result<Self, ToolError> {
        let mut sessions = ledger
            .lock()
            .map_err(|_| ToolError::Failed("host replay ledger unavailable".into()))?;
        let session = sessions
            .entry(key.session.clone())
            .or_insert_with(|| SessionReplayLedger::for_turn(key.turn));
        session.advance_to(key.turn)?;
        let calls = &mut session.calls;
        let input = trogonai_harness_types::ContentHash::of(arguments.as_bytes());
        if let Some(started) = calls.get_mut(&key.call) {
            if started.name != *name || started.input != input {
                return Err(ToolError::Denied(
                    "host call identity was reused with different input".into(),
                ));
            }
            if started.active || replay == HostToolReplayPolicy::Never {
                return Err(ToolError::Denied(
                    "host call already started; inspect its effects before requesting a new call".into(),
                ));
            }
            started.active = true;
        } else {
            if calls.len() >= MAX_RETAINED_HOST_CALLS {
                return Err(ToolError::Denied(
                    "host replay ledger capacity reached for this turn".into(),
                ));
            }
            calls.insert(
                key.call.clone(),
                StartedCall {
                    name: name.clone(),
                    input,
                    active: true,
                },
            );
        }
        Ok(Self {
            ledger: Arc::clone(ledger),
            key,
        })
    }
}

impl Drop for ActiveHostCall {
    fn drop(&mut self) {
        if let Ok(mut sessions) = self.ledger.lock()
            && let Some(session) = sessions.get_mut(&self.key.session)
            && session.turn == self.key.turn
            && let Some(started) = session.calls.get_mut(&self.key.call)
        {
            started.active = false;
        }
    }
}

#[async_trait(?Send)]
/// Executes host tools after the shared broker completes admission.
pub trait HostToolExecutor: Send + Sync {
    /// Runs a call for an embedding that has no typed invocation envelope.
    async fn call(
        &self,
        call_id: &ToolCallId,
        name: &ToolName,
        arguments_json: &str,
        max_result_bytes: usize,
    ) -> Result<ToolOutcome, ToolError>;

    /// Stages an optional retained mutation before permission.
    async fn stage_file_mutation(
        &self,
        invocation: HostToolInvocation,
    ) -> Result<Option<trogonai_harness_contracts::RetainedMutation>, ToolError> {
        let _ = invocation;
        Ok(None)
    }

    /// Runs one admitted call. A boundary executor sends its identity and
    /// limits along and checks the answer with
    /// [`bind_result_to_call`], so a result cannot be attributed to a call it
    /// did not answer.
    async fn call_admitted(&self, invocation: HostToolInvocation) -> Result<ToolOutcome, ToolError> {
        self.call(
            &invocation.call_id,
            &invocation.name,
            &invocation.arguments_json,
            usize::try_from(invocation.max_result_bytes.get()).unwrap_or(usize::MAX),
        )
        .await
    }
}

/// A host answered a different call than the one it was asked.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("host tool result answers call {answered:?}, expected call {expected:?}")]
pub struct MismatchedToolResultError {
    /// The call that was sent.
    pub expected: String,
    /// The call the result named.
    pub answered: String,
}

/// The name [`MismatchedToolResultError`] had before every error type ended in `Error`.
pub type MismatchedToolResult = MismatchedToolResultError;

/// Checks that a host result names the call it was produced for.
///
/// # Errors
///
/// Returns [`MismatchedToolResultError`] when `answered` is not `expected`. An
/// empty `answered` is a mismatch too: a host that does not echo the id has
/// not bound its result to anything.
pub fn bind_result_to_call(expected: &ToolCallId, answered: &str) -> Result<(), MismatchedToolResultError> {
    if answered == expected.as_str() {
        return Ok(());
    }
    Err(MismatchedToolResultError {
        expected: expected.as_str().to_owned(),
        answered: answered.to_owned(),
    })
}

/// Parsed host tools ready for registration.
///
/// Sessions must admit monotonically increasing turn identities. Each session
/// retains at most [`MAX_RETAINED_HOST_CALLS`] started identities for its current
/// turn, including failed and cancelled calls. A newer turn retires those records
/// only after active calls settle. Earlier turn identities are then rejected,
/// even for idempotent tools, using one latest-turn marker per session.
/// A durable embedding must retain started identities across runtime replacement.
pub struct HostToolRuntime {
    tools: Vec<Arc<HostTool>>,
    dynamic_tools: Vec<DynamicFunctionTool>,
    order: Vec<ToolName>,
}

impl std::fmt::Debug for HostToolRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostToolRuntime")
            .field("tools", &self.order)
            .field("dynamic_tools", &self.dynamic_tools)
            .finish()
    }
}

impl HostToolRuntime {
    /// Parses a JSON array of host tool definitions, or returns an empty runtime
    /// when `value` is absent.
    ///
    /// Generic non-hosted callers use this entry so every manifest tool keeps
    /// the conservative serial, non-replayable, approval-required default.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] when the manifest is malformed or out of bounds.
    pub fn parse(value: Option<&serde_json::Value>, executor: Arc<dyn HostToolExecutor>) -> Result<Self, ParseError> {
        let Some(value) = value else {
            return Ok(Self::empty());
        };
        Self::from_definitions(Self::parse_manifest(value)?, executor)
    }

    /// Parses a hosted JSON array of host tool definitions, or returns an empty
    /// runtime when `value` is absent.
    ///
    /// Unlike [`Self::parse`], this entry honors an explicit `executionPolicy`
    /// opt-in parsed by [`Self::parse_hosted_manifest`] and validates every
    /// definition through [`Self::from_definitions`], preserving standard
    /// approval (`requires_approval = true`), non-script-callability, and all
    /// size and replay invariants.
    ///
    /// Required callers: hosted ACP turn tool-set construction
    /// (`ActiveToolSet::for_turn` and `active_tool_set` when serving a hosted
    /// turn). Generic non-hosted ACP turns must continue calling [`Self::parse`].
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] when the hosted manifest is malformed, out of
    /// bounds, or declares contradictory or unauthorized tool behavior.
    pub fn parse_hosted(
        value: Option<&serde_json::Value>,
        executor: Arc<dyn HostToolExecutor>,
    ) -> Result<Self, ParseError> {
        let Some(value) = value else {
            return Ok(Self::empty());
        };
        Self::from_definitions(Self::parse_hosted_manifest(value)?, executor)
    }

    /// Validates a complete client catalog before a session and its executor exist.
    ///
    /// Generic non-hosted clients keep legacy serial, unknown-effect,
    /// non-replayable defaults regardless of extra fields in the JSON entry.
    ///
    /// # Errors
    /// Refuses malformed, duplicate or oversized declarations.
    pub fn parse_manifest(value: &serde_json::Value) -> Result<Vec<HostToolDefinition>, ParseError> {
        let Some(entries) = value.as_array() else {
            return Err(ParseError::InvalidHostTool);
        };
        let mut names = std::collections::BTreeSet::new();
        let mut definitions = Vec::with_capacity(entries.len());

        for entry in entries {
            let object = entry.as_object().ok_or(ParseError::InvalidHostTool)?;
            let spec = parse_manifest_spec(object, &mut names)?;
            definitions.push(HostToolDefinition::legacy(spec));
        }

        Ok(definitions)
    }

    /// Validates a hosted client tool catalog before a session and its executor
    /// exist, applying explicit opt-in [`HostToolExecutionPolicy`] declarations.
    ///
    /// Each entry must be a JSON object with `name`, `description`, and
    /// `inputSchema`, plus optional `exclusive` (boolean, defaults to `false`)
    /// and optional `executionPolicy` (object, defaults to
    /// [`HostToolExecutionPolicy::default`]).
    ///
    /// When `executionPolicy` is present, it accepts:
    /// - `effect`: `"unknown"`, `"read_only"`, or `"write"` (required)
    /// - `replay`: `"never"` or `"idempotent"` (required)
    /// - `concurrency`: `"serial"` or `{"boundedRead": 1..=64}` (optional; when
    ///   omitted, resolves via [`HostToolConcurrency::host_default`])
    ///
    /// Nonbehavioral top-level metadata keys are ignored for backward
    /// compatibility with legacy hosted manifests. Refuses unauthorized
    /// execution, scheduling, approval, or descriptor overrides (such as
    /// `requiresApproval`, `runsInParallel`, `providerExecuted`, `fileMutation`,
    /// `approvalPolicy`, `risk`, `parallel`, `concurrency`, `effect`, or
    /// `replay` at top level), unknown fields inside `executionPolicy`,
    /// out-of-bounds capacities, non-read-only bounded concurrency, and
    /// `exclusive: true` paired with bounded-read concurrency (explicit or
    /// defaulted). Standard approval and all manifest byte limits remain
    /// enforced.
    ///
    /// Required callers: hosted ACP initialization and preflight validation
    /// (`HostedTurn::parse` and `hosted::preflight::check`), paired with
    /// [`Self::parse_hosted`] when building the turn's runtime. Generic
    /// non-hosted clients must continue calling [`Self::parse_manifest`].
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] when the hosted manifest is malformed, duplicate,
    /// oversized, or requests unsupported or contradictory behavior.
    pub fn parse_hosted_manifest(value: &serde_json::Value) -> Result<Vec<HostToolDefinition>, ParseError> {
        let Some(entries) = value.as_array() else {
            return Err(ParseError::InvalidHostTool);
        };
        let mut names = std::collections::BTreeSet::new();
        let mut definitions = Vec::with_capacity(entries.len());

        for entry in entries {
            let object = entry.as_object().ok_or(ParseError::InvalidHostTool)?;
            let spec = parse_manifest_spec(object, &mut names)?;
            validate_hosted_entry_keys(object)?;
            let exclusive = parse_hosted_exclusive(object)?;
            let execution_policy = parse_hosted_execution_policy(object.get("executionPolicy"), exclusive)?;
            definitions.push(HostToolDefinition::hosted(spec, execution_policy));
        }

        Ok(definitions)
    }

    /// Builds a runtime from descriptors supplied by the typed embed contract.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] when definitions are invalid, duplicated, out of
    /// bounds, or request behavior the host-tool broker cannot enforce.
    pub fn from_definitions(
        definitions: Vec<HostToolDefinition>,
        executor: Arc<dyn HostToolExecutor>,
    ) -> Result<Self, ParseError> {
        Self::build(definitions, executor, Approval::AlwaysRequired)
    }

    /// Builds a runtime from descriptors of tools the application itself
    /// admitted, rather than descriptors an embedder authored.
    ///
    /// The one thing this permits that [`Self::from_definitions`] refuses is a
    /// tool that needs no approval, and only when the tool declares read-only
    /// risk, a read-only effect, and no file change. The caller is responsible
    /// for that declaration being true: it must have confined the tool to
    /// reading before describing it this way. Every other descriptor is held to
    /// the same rules as an embedder's.
    ///
    /// # Errors
    ///
    /// Returns [`ParseError`] as [`Self::from_definitions`] does, and for a tool
    /// that needs no approval without being read-only in every respect.
    pub fn from_admitted_definitions(
        definitions: Vec<HostToolDefinition>,
        executor: Arc<dyn HostToolExecutor>,
    ) -> Result<Self, ParseError> {
        Self::build(definitions, executor, Approval::WaivedForAdmittedReads)
    }

    fn build(
        definitions: Vec<HostToolDefinition>,
        executor: Arc<dyn HostToolExecutor>,
        approval: Approval,
    ) -> Result<Self, ParseError> {
        let mut tools = Vec::with_capacity(definitions.len());
        let mut dynamic_tools = Vec::with_capacity(definitions.len());
        let mut order = Vec::with_capacity(definitions.len());
        let mut seen = std::collections::BTreeSet::new();
        let replay_ledger = Arc::new(Mutex::new(HashMap::new()));

        for definition in definitions {
            let HostToolDefinition {
                spec:
                    ToolSpec {
                        name,
                        description,
                        input_schema,
                        risk,
                        permission_target,
                        permission_category,
                    },
                approval_policy,
                requires_approval,
                available,
                provider_executed,
                runs_in_parallel,
                execution_policy,
                advertised,
                guidance,
                presentation,
                file_mutation,
                arguments,
            } = definition;
            let reads_only = execution_policy.effect() == HostToolEffect::ReadOnly
                && risk == ToolRisk::ReadOnly
                && file_mutation.is_none();
            let approval_waived = !requires_approval && approval == Approval::WaivedForAdmittedReads && reads_only;
            if (!requires_approval && !approval_waived) || provider_executed || runs_in_parallel {
                return Err(ParseError::UnsupportedHostToolBehavior);
            }
            if execution_policy.effect() == HostToolEffect::ReadOnly
                && (risk != ToolRisk::ReadOnly || file_mutation.is_some())
            {
                return Err(ParseError::UnsupportedHostToolBehavior);
            }
            if execution_policy.effect() == HostToolEffect::Write && risk == ToolRisk::ReadOnly {
                return Err(ParseError::UnsupportedHostToolBehavior);
            }
            if !valid_name(name.as_str()) {
                return Err(ParseError::InvalidHostToolName);
            }
            if !seen.insert(name.clone()) {
                return Err(ParseError::DuplicateHostToolName);
            }
            if description.len() > MAX_DESCRIPTION_BYTES {
                return Err(ParseError::HostToolDescriptionTooLarge);
            }
            if !input_schema.is_object() {
                return Err(ParseError::InvalidHostTool);
            }
            let schema_json = serde_json::to_string(&input_schema).map_err(|_| ParseError::InvalidHostTool)?;
            if schema_json.len() > MAX_SCHEMA_BYTES {
                return Err(ParseError::HostToolSchemaTooLarge);
            }
            let spec = ToolSpec {
                name: name.clone(),
                description: description.clone(),
                input_schema: input_schema.clone(),
                risk,
                permission_target,
                permission_category,
            };
            dynamic_tools.push(DynamicFunctionTool {
                name: name.clone(),
                description,
                input_schema,
                mcp_binding: None,
            });
            order.push(name);
            let entries = entries_for(permission_target, file_mutation);
            tools.push(Arc::new(HostTool {
                spec,
                executor: Arc::clone(&executor),
                approval_policy,
                requires_approval,
                available,
                advertised,
                guidance,
                presentation,
                entries,
                file_mutation,
                admitted: approval == Approval::WaivedForAdmittedReads,
                execution_policy,
                arguments,
                replay_ledger: Arc::clone(&replay_ledger),
                read_authority: None,
            }));
        }

        Ok(Self {
            tools,
            dynamic_tools,
            order,
        })
    }

    fn empty() -> Self {
        Self {
            tools: Vec::new(),
            dynamic_tools: Vec::new(),
            order: Vec::new(),
        }
    }

    /// Whether the runtime carries any tools.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// Schemas the host advertised beside the built-in registry.
    #[must_use]
    pub fn dynamic_tools(&self) -> &[DynamicFunctionTool] {
        &self.dynamic_tools
    }

    /// Names in manifest order.
    #[must_use]
    pub fn order(&self) -> &[ToolName] {
        &self.order
    }

    /// Registers every host tool into `registry`.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::DuplicateName`] when a name is already taken.
    pub fn register_into(&self, registry: &mut Registry) -> Result<(), RegistryError> {
        for tool in &self.tools {
            registry.register(Arc::clone(tool) as Arc<dyn Tool>)?;
        }
        Ok(())
    }

    /// The effective host-tool set used for read-only name admission.
    #[must_use]
    pub fn read_only_names(&self) -> ReadOnlyTools {
        ReadOnlyTools::only(self.order.clone())
    }
}

fn parse_manifest_spec<'a>(
    object: &'a serde_json::Map<String, serde_json::Value>,
    names: &mut std::collections::BTreeSet<&'a str>,
) -> Result<ToolSpec, ParseError> {
    let name_value = object.get("name").ok_or(ParseError::InvalidHostTool)?;
    let description_value = object.get("description").ok_or(ParseError::InvalidHostTool)?;
    let schema_value = object.get("inputSchema").ok_or(ParseError::InvalidHostTool)?;
    let name_str = name_value.as_str().ok_or(ParseError::InvalidHostTool)?;
    let description = description_value.as_str().ok_or(ParseError::InvalidHostTool)?;
    let schema_object = schema_value.as_object().ok_or(ParseError::InvalidHostTool)?;

    if !valid_name(name_str) {
        return Err(ParseError::InvalidHostToolName);
    }
    if !names.insert(name_str) {
        return Err(ParseError::DuplicateHostToolName);
    }
    if description.len() > MAX_DESCRIPTION_BYTES {
        return Err(ParseError::HostToolDescriptionTooLarge);
    }
    let schema_json = serde_json::to_string(schema_object).map_err(|_| ParseError::InvalidHostTool)?;
    if schema_json.len() > MAX_SCHEMA_BYTES {
        return Err(ParseError::HostToolSchemaTooLarge);
    }
    let input_schema: serde_json::Value =
        serde_json::from_str(&schema_json).map_err(|_| ParseError::InvalidHostTool)?;

    let name = ToolName::new(name_str).map_err(|_| ParseError::InvalidHostToolName)?;
    Ok(ToolSpec {
        name,
        description: description.to_owned(),
        input_schema,
        risk: ToolRisk::Reversible,
        permission_target: PermissionTarget::ToolName,
        permission_category: None,
    })
}

fn is_unauthorized_hosted_behavior_key(key: &str) -> bool {
    matches!(
        key,
        "requiresApproval"
            | "requires_approval"
            | "approvalPolicy"
            | "approval_policy"
            | "autoApprove"
            | "auto_approve"
            | "runsInParallel"
            | "runs_in_parallel"
            | "parallel"
            | "maxConcurrency"
            | "max_concurrency"
            | "replayPolicy"
            | "replay_policy"
            | "providerExecuted"
            | "provider_executed"
            | "fileMutation"
            | "file_mutation"
            | "risk"
            | "permissionTarget"
            | "permission_target"
            | "permissionCategory"
            | "permission_category"
            | "scriptCallable"
            | "script_callable"
            | "available"
            | "advertised"
            | "guidance"
            | "presentation"
            | "arguments"
    )
}

fn validate_hosted_entry_keys(object: &serde_json::Map<String, serde_json::Value>) -> Result<(), ParseError> {
    for key in object.keys() {
        match key.as_str() {
            "name" | "description" | "inputSchema" | "exclusive" | "executionPolicy" => continue,
            "execution_policy" => return Err(ParseError::InvalidHostTool),
            "effect" | "concurrency" | "replay" => return Err(ParseError::UnsupportedHostToolBehavior),
            other if is_unauthorized_hosted_behavior_key(other) => {
                return Err(ParseError::UnsupportedHostToolBehavior);
            }
            // Nonbehavioral top-level metadata remains ignored for backward compatibility
            // with legacy hosted manifests.
            _ => continue,
        }
    }
    Ok(())
}

fn parse_hosted_exclusive(object: &serde_json::Map<String, serde_json::Value>) -> Result<bool, ParseError> {
    match object.get("exclusive") {
        None => Ok(false),
        Some(value) => value.as_bool().ok_or(ParseError::InvalidHostTool),
    }
}

fn parse_hosted_execution_policy(
    value: Option<&serde_json::Value>,
    exclusive: bool,
) -> Result<HostToolExecutionPolicy, ParseError> {
    let Some(value) = value else {
        return Ok(HostToolExecutionPolicy::default());
    };
    let object = value.as_object().ok_or(ParseError::InvalidHostTool)?;
    for key in object.keys() {
        if matches!(key.as_str(), "effect" | "concurrency" | "replay") {
            continue;
        }
        if is_unauthorized_hosted_behavior_key(key.as_str()) {
            return Err(ParseError::UnsupportedHostToolBehavior);
        }
        return Err(ParseError::InvalidHostTool);
    }
    let effect = match object.get("effect").and_then(serde_json::Value::as_str) {
        Some("unknown") => HostToolEffect::Unknown,
        Some("read_only") => HostToolEffect::ReadOnly,
        Some("write") => HostToolEffect::Write,
        _ => return Err(ParseError::InvalidHostTool),
    };
    let replay = match object.get("replay").and_then(serde_json::Value::as_str) {
        Some("never") => HostToolReplayPolicy::Never,
        Some("idempotent") => HostToolReplayPolicy::Idempotent,
        _ => return Err(ParseError::InvalidHostTool),
    };
    let concurrency = match object.get("concurrency") {
        None => HostToolConcurrency::host_default(effect, replay),
        Some(raw) => parse_hosted_concurrency(raw)?,
    };
    let policy = HostToolExecutionPolicy::new(effect, concurrency, replay)
        .map_err(|_| ParseError::UnsupportedHostToolBehavior)?;
    if exclusive && matches!(policy.concurrency(), HostToolConcurrency::BoundedRead(_)) {
        return Err(ParseError::UnsupportedHostToolBehavior);
    }
    Ok(policy)
}

fn parse_hosted_concurrency(value: &serde_json::Value) -> Result<HostToolConcurrency, ParseError> {
    match value {
        serde_json::Value::String(mode) if mode == "serial" => Ok(HostToolConcurrency::Serial),
        serde_json::Value::Object(map) if map.len() == 1 => {
            let capacity_value = map.get("boundedRead").ok_or(ParseError::InvalidHostTool)?;
            let raw_capacity = capacity_value.as_u64().ok_or(ParseError::InvalidHostTool)?;
            let capacity = usize::try_from(raw_capacity)
                .ok()
                .and_then(|value| ToolConcurrencyCapacity::new(value).ok())
                .ok_or(ParseError::UnsupportedHostToolBehavior)?;
            Ok(HostToolConcurrency::BoundedRead(capacity))
        }
        _ => Err(ParseError::InvalidHostTool),
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && name.bytes().all(|byte| {
            matches!(
                byte,
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-'
            )
        })
}

/// Whether a descriptor may say its tool needs no approval.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Approval {
    /// An embedder authored the descriptor, so every call is approved.
    AlwaysRequired,
    /// The application admitted the tool itself and may waive approval for one
    /// that only reads.
    WaivedForAdmittedReads,
}

#[derive(Clone)]
struct HostTool {
    spec: ToolSpec,
    executor: Arc<dyn HostToolExecutor>,
    approval_policy: ApprovalPolicy,
    requires_approval: bool,
    available: bool,
    advertised: bool,
    guidance: Option<String>,
    presentation: CallPresentation,
    entries: TargetEntries,
    file_mutation: Option<HostFileMutation>,
    /// Whether the application admitted the tool itself, rather than taking an
    /// embedder's word for what it does.
    admitted: bool,
    execution_policy: HostToolExecutionPolicy,
    arguments: ArgumentMapping,
    replay_ledger: ReplayLedger,
    /// The target captured before a person was asked about this call.
    read_authority: Option<crate::read_access::ReadExecutionAuthority>,
}

#[async_trait(?Send)]
impl Tool for HostTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn canonical_arguments(&self, arguments: &serde_json::Value) -> Option<serde_json::Value> {
        self.arguments.canonical_arguments(arguments)
    }

    fn validate(&self, arguments: &serde_json::Value) -> Result<(), String> {
        self.arguments
            .validate(arguments)
            .map_err(|error| self.arguments.offered_text(&error, self.spec.name.as_str()))
    }

    fn requires_approval(&self) -> bool {
        self.requires_approval
    }

    /// The application admitted the tool, and it either reads unattended or
    /// declares the one file change it makes; see
    /// [`HostToolRuntime::from_admitted_definitions`]. An embedder's own tool is
    /// never opted in by being registered, whatever it declares: nobody checked
    /// that the declaration is all it does.
    fn script_callable(&self) -> bool {
        self.admitted && ((!self.requires_approval && self.reads_only()) || self.file_mutation.is_some())
    }

    fn declared_file_change(&self) -> Option<HostFileMutation> {
        self.file_mutation
    }

    fn runs_in_parallel(&self) -> bool {
        matches!(self.execution_policy.concurrency(), HostToolConcurrency::BoundedRead(_))
    }

    fn parallel_capacity(&self) -> ToolConcurrencyCapacity {
        match self.execution_policy.concurrency() {
            HostToolConcurrency::Serial => ToolConcurrencyCapacity::SERIAL,
            HostToolConcurrency::BoundedRead(capacity) => capacity,
        }
    }

    fn host_execution_policy(&self) -> Option<HostToolExecutionPolicy> {
        Some(self.execution_policy)
    }

    fn approval_policy(&self) -> ApprovalPolicy {
        self.approval_policy
    }

    fn is_available(&self, _host: &trogonai_harness_host::Host) -> bool {
        self.available
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Err(ToolError::Denied(
            "host tool call did not carry admitted turn authority".to_owned(),
        ))
    }

    async fn call_admitted(
        &self,
        arguments: serde_json::Value,
        context: &ToolContext,
        admitted: AdmittedToolInvocation,
    ) -> Result<ToolOutcome, ToolError> {
        self.call_host(arguments, context, admitted, None, None).await
    }

    /// The approved external target, when there is one, travels with the call.
    async fn call_with_permissions(
        &self,
        arguments: serde_json::Value,
        context: &ToolContext,
        invocation: Option<AdmittedToolInvocation>,
        permissions: &dyn trogonai_harness_contracts::PermissionGate,
    ) -> Result<ToolOutcome, ToolError> {
        let Some(admitted) = invocation else {
            return self.call(arguments, context).await;
        };
        let Some(read) = self.read_access(&arguments, context, permissions).await? else {
            return self.call_host(arguments, context, admitted, None, None).await;
        };
        let (judge, answering) =
            crate::search_read_judge::SearchReadJudge::serve(permissions, &self.spec, context, read.authorization);
        let call = self.call_host(arguments, context, admitted, read.approved, Some(judge));
        futures_util::pin_mut!(call, answering);
        match futures_util::future::select(call, answering).await {
            futures_util::future::Either::Left((outcome, _)) => outcome,
            futures_util::future::Either::Right((never, _)) => match never {},
        }
    }

    fn search_read_root<'a>(&self, arguments: &'a serde_json::Value) -> Option<&'a str> {
        self.read_path(arguments)
    }

    fn with_execution_authority(&self, authority: &dyn std::any::Any) -> Option<Arc<dyn Tool>> {
        let authority = authority.downcast_ref::<crate::read_access::ReadExecutionAuthority>()?;
        let mut tool = self.clone();
        tool.read_authority = Some(authority.clone());
        Some(Arc::new(tool))
    }

    async fn stage_file_mutation(
        &self,
        call: &trogonai_harness_types::ToolCall,
        context: &ToolContext,
        admitted: AdmittedToolInvocation,
    ) -> Result<Option<trogonai_harness_contracts::RetainedMutation>, ToolError> {
        if !self.file_mutation.is_some_and(HostFileMutation::stages_content) {
            return Ok(None);
        }
        let mut arguments_json = call.arguments_json.clone();
        if self.arguments.is_active() {
            let arguments = serde_json::from_str::<serde_json::Value>(&arguments_json)
                .map_err(|error| ToolError::InvalidArguments(format!("arguments were not valid JSON: {error}")))?;
            let canonical = self.arguments.canonical_arguments(&arguments);
            if let Some(canonical) = &canonical {
                arguments_json =
                    serde_json::to_string(canonical).map_err(|error| ToolError::Failed(error.to_string()))?;
            }
            self.validate(canonical.as_ref().unwrap_or(&arguments))
                .map_err(ToolError::InvalidArguments)?;
        }
        self.executor
            .stage_file_mutation(HostToolInvocation {
                session_id: context.session_id.clone(),
                turn_id: admitted.turn_id,
                call_id: call.id.clone(),
                name: call.name.clone(),
                arguments_json,
                workspace_ids: context
                    .workspace_roots
                    .iter()
                    .enumerate()
                    .map(|(i, _)| format!("workspace-{i}"))
                    .collect(),
                input_bytes: admitted.input_bytes,
                max_result_bytes: admitted.max_result_bytes,
                deadline: admitted.deadline,
                cancel: context.cancel.clone(),
                replay_policy: self.execution_policy.replay(),
                approved_read: None,
                home: context.home.clone(),
                read_judge: None,
            })
            .await
    }

    fn is_advertised(&self) -> bool {
        self.advertised
    }

    fn guidance(&self) -> Option<&str> {
        self.guidance.as_deref()
    }

    fn presentation(&self) -> CallPresentation {
        self.presentation.clone()
    }

    fn target_entries(&self) -> TargetEntries {
        self.entries
    }

    fn created_directory(&self, arguments: &serde_json::Value) -> Option<String> {
        // Only a declared directory creation answers: a tool that names a path
        // and might do anything else with it must not skip the reviewer.
        if self.file_mutation != Some(HostFileMutation::CreateDirectory) {
            return None;
        }
        arguments
            .get("path")
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned)
    }

    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        self.file_mutation
            .filter(|mutation| mutation.stages_content())
            .map(|_| self as &dyn FileMutationTool)
    }
}

impl HostTool {
    /// Whether the tool reads in every respect: its risk, its declared effect,
    /// and having no file change to make.
    fn reads_only(&self) -> bool {
        self.spec.risk == ToolRisk::ReadOnly
            && self.execution_policy.effect() == HostToolEffect::ReadOnly
            && self.file_mutation.is_none()
    }

    async fn call_host(
        &self,
        arguments: serde_json::Value,
        context: &ToolContext,
        admitted: AdmittedToolInvocation,
        approved_read: Option<trogonai_harness_contracts::permission::ApprovedReadTarget>,
        read_judge: Option<crate::search_read_judge::SearchReadJudge>,
    ) -> Result<ToolOutcome, ToolError> {
        let arguments_json = serde_json::to_string(&arguments).map_err(|error| ToolError::Failed(error.to_string()))?;
        let actual_input_bytes = u64::try_from(arguments_json.len()).unwrap_or(u64::MAX);
        if actual_input_bytes > admitted.input_bytes.get() {
            return Err(ToolError::Denied("host tool input grew after admission".to_owned()));
        }
        let input_bytes = std::num::NonZeroU64::new(actual_input_bytes)
            .ok_or_else(|| ToolError::InvalidArguments("host tool input must not be empty".to_owned()))?;
        if context.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let _active = ActiveHostCall::claim(
            &self.replay_ledger,
            InvocationKey {
                session: context.session_id.clone(),
                turn: admitted.turn_id,
                call: context.call_id.clone(),
            },
            &self.spec.name,
            &arguments_json,
            self.execution_policy.replay(),
        )?;
        let workspace_ids = context
            .workspace_roots
            .iter()
            .enumerate()
            .map(|(index, _)| format!("workspace-{index}"))
            .collect();
        let call = self.executor.call_admitted(HostToolInvocation {
            session_id: context.session_id.clone(),
            turn_id: admitted.turn_id,
            call_id: context.call_id.clone(),
            name: self.spec.name.clone(),
            arguments_json,
            workspace_ids,
            input_bytes,
            max_result_bytes: admitted.max_result_bytes,
            deadline: admitted.deadline,
            cancel: context.cancel.clone(),
            replay_policy: self.execution_policy.replay(),
            approved_read,
            home: context.home.clone(),
            read_judge,
        });
        let cancelled = context.cancel.cancelled();
        futures_util::pin_mut!(call, cancelled);
        let outcome = match futures_util::future::select(call, cancelled).await {
            futures_util::future::Either::Left((outcome, _)) => outcome?,
            futures_util::future::Either::Right(((), _)) => return Err(ToolError::Cancelled),
        };
        if self.execution_policy.effect() == HostToolEffect::ReadOnly
            && (!outcome.touched_paths.is_empty()
                || outcome.artifacts.is_some()
                || outcome.observations.as_ref().is_some_and(|observations| {
                    observations.turn_ending.is_some() || observations.selected_dynamic_tool.is_some()
                }))
        {
            return Err(ToolError::Failed("read-only host tool returned side effects".into()));
        }
        Ok(outcome)
    }

    /// The path argument of an unattended read, trimmed as the file tools trim
    /// it, or `None` for any other tool.
    ///
    /// Only a tool the application admitted as read-only and unattended, whose
    /// permission target is a path, may be lent a target outside the
    /// workspace. Everything else keeps the workspace it was admitted with.
    fn read_path<'a>(&self, arguments: &'a serde_json::Value) -> Option<&'a str> {
        if self.requires_approval || self.spec.risk != ToolRisk::ReadOnly || self.file_mutation.is_some() {
            return None;
        }
        let path = arguments
            .get("path")
            .and_then(serde_json::Value::as_str)
            .map(|path| path.trim_matches(|character| matches!(character, ' ' | '\t' | '\r' | '\n')));
        match self.spec.permission_target {
            PermissionTarget::PathExisting => path.filter(|path| !path.is_empty()),
            PermissionTarget::PathOptionalExisting => Some(path.filter(|path| !path.is_empty()).unwrap_or(".")),
            _ => None,
        }
    }

    /// What the live gate settles for a read-only call's root: the target
    /// outside the workspace it may read, if any, and how far the root's own
    /// approval reaches below it.
    ///
    /// The gate judged the path when it admitted the call; this holds the
    /// canonical path and its identity together and asks the live gate about
    /// exactly that, so a path retargeted in between is judged as what it now
    /// is. A path inside the workspace, or one that no longer resolves, lends
    /// nothing: the call keeps only the workspace, which refuses any path
    /// outside it. A held target outside the workspace the gate refuses fails
    /// the call. `None` for a tool that reads no path.
    async fn read_access(
        &self,
        arguments: &serde_json::Value,
        context: &ToolContext,
        permissions: &dyn trogonai_harness_contracts::PermissionGate,
    ) -> Result<Option<ReadAccess>, ToolError> {
        let Some(requested) = self.read_path(arguments) else {
            return Ok(None);
        };
        // What the root settles for its descendants is unknown until it is
        // judged; until then a file that needs approval is not read.
        let unjudged = ReadAccess {
            approved: None,
            authorization: ReadRootAuthorization::DefaultRead,
        };
        let Some(workspace) = context.primary_root() else {
            return Ok(Some(unjudged));
        };
        let approved = self.read_authority.is_some();
        let captured = match &self.read_authority {
            Some(authority) => authority.root_for(&self.spec, arguments, context),
            None => crate::read_access::ReadRoot::capture(requested, context)
                .await
                .map(Arc::new),
        };
        let Ok(root) = captured else {
            return Ok(Some(unjudged));
        };
        // A `~` path is named by its absolute location even when home is
        // inside the workspace, where the workspace would read `~` as a
        // directory name.
        if trogonai_harness_types::path::path_inside(workspace, root.path()) && !requested.starts_with('~') {
            // Admission already settled the root itself; only how far its
            // approval reaches is asked here, so a root the gate cannot judge
            // again leaves its files to be judged one by one.
            return match root.authorize(permissions, &self.spec, context, approved).await {
                Ok(authorization) => Ok(Some(ReadAccess {
                    approved: None,
                    authorization,
                })),
                Err(trogonai_harness_host::SearchReadError::Cancelled) => Err(ToolError::Cancelled),
                // A gate that cannot judge a held read, or a root no longer
                // what the approval held, fails the call: an empty page
                // would read as "nothing matches".
                Err(error @ trogonai_harness_host::SearchReadError::Unsupported) => {
                    Err(ToolError::Failed(error.to_string()))
                }
                Err(error @ trogonai_harness_host::SearchReadError::Denied) if approved => {
                    Err(ToolError::Denied(error.to_string()))
                }
                Err(_) => Ok(Some(unjudged)),
            };
        }
        let authorization = root
            .authorize(permissions, &self.spec, context, approved)
            .await
            .map_err(|error| match error {
                trogonai_harness_host::SearchReadError::Cancelled => ToolError::Cancelled,
                _ => ToolError::Denied(format!("{} may not read {}", self.spec.name, root.path().display())),
            })?;
        // The held resource travels with the target, so the role reads the
        // object judged here rather than opening the path again.
        Ok(Some(ReadAccess {
            approved: Some(trogonai_harness_contracts::permission::ApprovedReadTarget::new(
                trogonai_harness_contracts::permission::ResolvedReadTarget {
                    canonical_path: root.path().to_path_buf(),
                    identity: root.identity(),
                },
                root.held(),
            )),
            authorization,
        }))
    }
}

/// What the live gate settled for a read-only call's root.
struct ReadAccess {
    /// The held target outside the workspace the call may read.
    approved: Option<trogonai_harness_contracts::permission::ApprovedReadTarget>,
    /// How far the root's own approval reaches below it.
    authorization: crate::read_access::ReadRootAuthorization,
}

impl FileMutationTool for HostTool {
    fn mutation_input(&self, arguments: &serde_json::Value) -> Result<MutationInput, ToolError> {
        // A host serving a file tool admits its calls through the native
        // decode, so a call is refused in the same words wherever it runs,
        // with the names the model was offered in place of the tool's own.
        let canonical = self.arguments.canonical_arguments(arguments);
        let arguments = canonical.as_ref().unwrap_or(arguments);
        self.validate(arguments).map_err(ToolError::InvalidArguments)?;
        match self.file_mutation {
            Some(HostFileMutation::Write) => crate::mutation_arguments::write_input(arguments),
            Some(HostFileMutation::Edit) => crate::mutation_arguments::edit_input(arguments),
            Some(
                HostFileMutation::CreateDirectory
                | HostFileMutation::Remove
                | HostFileMutation::Rename
                | HostFileMutation::Copy,
            )
            | None => Err(ToolError::InvalidArguments(
                "this host tool is not a file mutation".to_owned(),
            )),
        }
        .map_err(|error| self.arguments.offered_error(error, self.spec.name.as_str()))
    }
}

/// The entries a host tool's permission target names.
///
/// A create or parent target is judged as the directory that holds the entry.
/// A file target is the entry itself, and selection then walks to its parent.
/// A declared removal names whatever is there, a file or an empty directory,
/// as the native `delete_file` does; a move is told by what it reads from, and
/// a copy names files, as `rename_file` and `copy_file` do.
fn entries_for(target: PermissionTarget, mutation: Option<HostFileMutation>) -> TargetEntries {
    match mutation {
        Some(HostFileMutation::Remove) => return TargetEntries::Observed(ObservedEntry::Only),
        Some(HostFileMutation::Rename) => return TargetEntries::Observed(ObservedEntry::Source),
        Some(HostFileMutation::Copy) => return TargetEntries::Every(TargetEntryKind::File),
        Some(HostFileMutation::Write | HostFileMutation::Edit | HostFileMutation::CreateDirectory) | None => {}
    }
    match target {
        PermissionTarget::PathExisting => TargetEntries::Every(TargetEntryKind::File),
        PermissionTarget::PathCreateParent
        | PermissionTarget::PathExistingParent
        | PermissionTarget::PathOptionalExisting => TargetEntries::Every(TargetEntryKind::Directory),
        PermissionTarget::ToolName | PermissionTarget::CommandCwd | PermissionTarget::Url => TargetEntries::Untracked,
    }
}

#[cfg(test)]
mod tests;
