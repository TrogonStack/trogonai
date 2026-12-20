//! Making a selected dynamic MCP tool callable for one model step.
//!
//! Three answers rather than two, because "there is no such tool" and "you have
//! not selected that tool yet" are different things to tell a model that is
//! about to try again, and only the second one has a next move behind it.

use std::sync::{Arc, OnceLock};
use std::time::UNIX_EPOCH;

use async_trait::async_trait;
use serde::Serialize;

use trogonai_harness_contracts::{
    CallPresentation, ExecutionFailure, PermissionTarget, Tool, ToolContext, ToolError, ToolObservations, ToolOutcome,
    ToolRisk, ToolSpec, TurnEnding,
};
use trogonai_harness_host::Clock;
use trogonai_harness_mcp::call_result::CallStatus;
use trogonai_harness_mcp::runtime::{
    Access, CallMeta, DynamicToolCaller, RuntimeError, is_advertised_dynamic_tool_name,
};
use trogonai_harness_types::hash::ContentHasher;
use trogonai_harness_types::{DurableToolText, SessionId, ToolActivityKind, ToolCallId, ToolName, TurnId};

mod constants;
pub use constants::{DYNAMIC_TOOL_DESCRIPTION, REPEATED_CALL_NOTE};

/// Whether a name the model called names a dynamic MCP tool it may run.
#[derive(Debug)]
pub enum Resolution {
    /// It does, and this is the tool.
    Registered(Box<DynamicMcpTool>),
    /// There is a runtime, but the model has not selected that tool this step.
    NotSelected,
    /// There is nothing behind that name at all.
    Unsupported,
}

/// Decides what to do about a name the model called that no registered tool has.
///
/// That is not a state here: either there is something to call dynamic tools with or there is
/// not.
#[must_use]
pub fn resolve(advertised: &[&str], caller: Option<&Arc<dyn DynamicToolCaller>>, name: &str) -> Resolution {
    let advertised = is_advertised_dynamic_tool_name(advertised, name);
    let Some(caller) = caller else {
        return Resolution::Unsupported;
    };
    if !advertised {
        return Resolution::NotSelected;
    }
    let Ok(tool_name) = ToolName::new(name) else {
        return Resolution::Unsupported;
    };
    Resolution::Registered(Box::new(DynamicMcpTool::new(tool_name, Arc::clone(caller))))
}

/// What the model is told when it calls a name nothing answers to.
#[must_use]
pub fn unsupported_tool_message(name: &str) -> String {
    format!("Unsupported tool: {name}")
}

/// The input schema of a tool that takes an object and names no properties.
#[derive(Serialize)]
struct EmptyObjectSchema {
    #[serde(rename = "type")]
    kind: &'static str,
    properties: EmptyProperties,
}

/// An object with no members.
#[derive(Serialize)]
struct EmptyProperties {}

#[expect(clippy::expect_used, reason = "an object schema of fixed strings always serializes")]
fn empty_object_schema() -> serde_json::Value {
    serde_json::to_value(EmptyObjectSchema {
        kind: "object",
        properties: EmptyProperties {},
    })
    .expect("an object schema of fixed strings always serializes")
}

/// Names one run of this process, so a key can tell it from the run before a restart.
///
/// A session with no journal numbers its turns from a per-process counter, so a restart that
/// keeps the session id starts them again from the beginning and a turn and call id repeat.
/// This is what stays different across that restart; it is the same for the life of the
/// process, so a call that is dispatched twice within one run keeps its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestartNonce(u64);

impl RestartNonce {
    /// A nonce with this value, for a caller that names a run itself.
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// The nonce of this process, fixed by the first time `clock` is read for it.
    #[must_use]
    pub fn of_process(clock: &dyn Clock) -> Self {
        static PROCESS: OnceLock<u64> = OnceLock::new();
        Self(*PROCESS.get_or_init(|| {
            clock
                .now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX))
        }))
    }
}

/// The action a call asks its server for, as the idempotency key names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallOperation {
    /// The call that first asked for the action.
    pub call: ToolCallId,
    /// Whether this call asks again for what an interrupted call asked for.
    pub repeats: bool,
}

/// One dynamic MCP tool, standing in front of the runtime that runs it.
pub struct DynamicMcpTool {
    spec: ToolSpec,
    caller: Arc<dyn DynamicToolCaller>,
    turn: Option<TurnId>,
    child: Option<SessionId>,
    restart: Option<RestartNonce>,
    operation: Option<CallOperation>,
}

impl DynamicMcpTool {
    /// The tool called `name`, run through `caller`.
    #[must_use]
    pub fn new(name: ToolName, caller: Arc<dyn DynamicToolCaller>) -> Self {
        Self {
            spec: ToolSpec {
                name,
                description: DYNAMIC_TOOL_DESCRIPTION.to_owned(),
                input_schema: empty_object_schema(),
                risk: ToolRisk::Reversible,
                permission_target: PermissionTarget::default(),
                permission_category: None,
            },
            caller,
            turn: None,
            child: None,
            restart: None,
            operation: None,
        }
    }

    /// The same tool, serving a call made in `turn`.
    ///
    /// The turn is part of the idempotency key: a provider that numbers call
    /// ids per response reuses `call_0` in every turn, and the key must still
    /// tell those calls apart. `None` is a call whose turn is not known, which
    /// keeps the key to the session and call id alone.
    #[must_use]
    pub const fn in_turn(mut self, turn: Option<TurnId>) -> Self {
        self.turn = turn;
        self
    }

    /// The same tool, serving a call made by the subagent child whose session is `child`, when
    /// it is one.
    ///
    /// A child's tool context is cut from its parent's, so the context's session id names the
    /// parent. The key then names the child as well, or turns of two children, or of a child
    /// and its parent, that have the same number would share keys.
    #[must_use]
    pub fn in_child(mut self, child: Option<SessionId>) -> Self {
        self.child = child;
        self
    }

    /// The same tool, for a session whose turn ids do not survive a restart.
    ///
    /// Without a journal the turn id comes from a counter that starts over with the
    /// process, so the key also names the run. A session with a journal keeps its turn
    /// and call ids across a restart and a recovery has to keep its key, so it passes
    /// `None`.
    #[must_use]
    pub const fn across_restarts(mut self, restart: Option<RestartNonce>) -> Self {
        self.restart = restart;
        self
    }

    /// The same tool, serving a call that asks for `operation`.
    ///
    /// The key then names the operation's call, so a repeat of an interrupted call carries the
    /// interrupted call's key, and its result tells the model so. `None` is a call that is its
    /// own operation.
    #[must_use]
    pub fn for_operation(mut self, operation: Option<CallOperation>) -> Self {
        self.operation = operation;
        self
    }
}

impl std::fmt::Debug for DynamicMcpTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DynamicMcpTool")
            .field("name", &self.spec.name)
            .finish_non_exhaustive()
    }
}

#[async_trait(?Send)]
impl Tool for DynamicMcpTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    // Its approval posture arrived at runtime from an MCP server this session
    // does not control, so it is treated as needing approval regardless of
    // what that server advertised.
    fn requires_approval(&self) -> bool {
        true
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Mcp)
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.call_with_access(arguments, Access::Unrestricted, context).await
    }
}

/// The key an MCP server can deduplicate this tool call by.
///
/// It digests the session, the turn and the call id. A call id is unique within
/// a turn (the turn refuses a reused one), but a provider that numbers ids per
/// response hands out `call_0` again in the next turn, so the turn belongs in
/// the key. It stays the same when the journal reruns the call after a
/// restart, because the rerun keeps its turn and call id; it differs between
/// sessions whose models reuse a call id, and it does not tell a third-party
/// server the session id. A session with no journal also puts the run in the
/// key, because its turn numbers start over after a restart. A subagent child's call also
/// names the child, because it carries its parent's session id; see
/// [`DynamicMcpTool::in_child`]. `call` is the call's own id unless it repeats an
/// interrupted one; see [`DynamicMcpTool::for_operation`].
fn idempotency_key(
    context: &ToolContext,
    call: &ToolCallId,
    turn: Option<TurnId>,
    child: Option<&SessionId>,
    restart: Option<RestartNonce>,
) -> String {
    let mut hasher = ContentHasher::new();
    hasher.update(b"trogonai.mcp.idempotency-key.v2\0");
    hasher.update(context.session_id.as_str().as_bytes());
    hasher.update(b"\0");
    if let Some(child) = child {
        hasher.update(b"child\0");
        hasher.update(child.as_str().as_bytes());
        hasher.update(b"\0");
    }
    match turn {
        Some(turn) => hasher.update(turn.get().to_string().as_bytes()),
        None => hasher.update(b"-"),
    }
    hasher.update(b"\0");
    hasher.update(call.as_str().as_bytes());
    if let Some(RestartNonce(run)) = restart {
        hasher.update(b"\0run\0");
        hasher.update(run.to_string().as_bytes());
    }
    hasher.finish().to_string()
}

impl DynamicMcpTool {
    /// Borrows this tool under the authority of one child call.
    #[must_use]
    pub fn with_access<'a>(&'a self, access: Access<'a>) -> ScopedDynamicMcpTool<'a> {
        ScopedDynamicMcpTool { tool: self, access }
    }

    async fn call_with_access(
        &self,
        arguments: serde_json::Value,
        access: Access<'_>,
        context: &ToolContext,
    ) -> Result<ToolOutcome, ToolError> {
        // The server is told which tool call asked, so its spans join the
        // turn's trace when it is traced itself, and so it can recognise a
        // rerun of the same call.
        let traceparent = context.trace_parent.map(|span| span.traceparent());
        let call = self
            .operation
            .as_ref()
            .map_or(&context.call_id, |operation| &operation.call);
        let idempotency_key = idempotency_key(context, call, self.turn, self.child.as_ref(), self.restart);
        let answer = self
            .caller
            .call_with_meta(
                self.spec.name.as_str(),
                &arguments.to_string(),
                access,
                CallMeta {
                    traceparent: traceparent.as_deref(),
                    idempotency_key: Some(&idempotency_key),
                },
            )
            .await
            .map_err(|failure| self.execution_failure(&failure))?;

        let Some(mut result) = answer else {
            return Err(ToolError::Failed(unsupported_tool_message(self.spec.name.as_str())));
        };

        let is_error = result.status != CallStatus::Success;
        if !is_error && self.operation.as_ref().is_some_and(|operation| operation.repeats) {
            // Ahead of the answer, where a cut to the output ceiling cannot drop it.
            result.model_output.insert_str(0, REPEATED_CALL_NOTE);
            // A long answer is shown from its complete text instead, which is worth more than the
            // note when there is no room for both.
            result.durable_text = result.durable_text.map(|complete| {
                DurableToolText::new(format!("{REPEATED_CALL_NOTE}{}", complete.as_str())).unwrap_or(complete)
            });
        }
        if !result.images.is_empty() || result.durable_text.is_some() {
            let mut outcome = ToolOutcome::text(result.model_output).with_images(result.images);
            outcome.durable_text = result.durable_text;
            if is_error {
                outcome = outcome.as_error();
            }
            if result.status == CallStatus::InputRequired {
                outcome.observations = Some(Box::new(ToolObservations {
                    turn_ending: Some(TurnEnding::McpInputRequired),
                    ..ToolObservations::default()
                }));
            }
            return Ok(outcome);
        }

        match result.status {
            CallStatus::Success => Ok(ToolOutcome::text(result.model_output)),
            CallStatus::ToolFailure | CallStatus::ProtocolFailure => Err(ToolError::Failed(result.model_output)),
            CallStatus::InputRequired => Err(ToolError::Reported {
                message: result.model_output,
                observations: Box::new(ToolObservations {
                    turn_ending: Some(TurnEnding::McpInputRequired),
                    ..ToolObservations::default()
                }),
            }),
        }
    }
}

/// A dynamic MCP tool borrowing captured authority for one dispatch.
pub struct ScopedDynamicMcpTool<'a> {
    tool: &'a DynamicMcpTool,
    access: Access<'a>,
}

#[async_trait(?Send)]
impl Tool for ScopedDynamicMcpTool<'_> {
    fn spec(&self) -> &ToolSpec {
        self.tool.spec()
    }
    fn requires_approval(&self) -> bool {
        self.tool.requires_approval()
    }
    fn presentation(&self) -> CallPresentation {
        self.tool.presentation()
    }
    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.tool.call_with_access(arguments, self.access, context).await
    }
}

impl DynamicMcpTool {
    /// The failure body a runtime that could not make the call produces.
    fn execution_failure(&self, failure: &RuntimeError) -> ToolError {
        let RuntimeError::Failed { message } = failure;
        ToolError::Failed(ExecutionFailure::from_error_name(self.spec.name.clone(), message).to_json())
    }
}

#[cfg(test)]
mod tests;
