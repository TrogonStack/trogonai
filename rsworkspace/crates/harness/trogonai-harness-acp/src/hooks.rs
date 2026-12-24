//! Opt-in, observe-only hook notifications (`_libtrogonai/hook`) for hosts
//! that want a stable stream of semantic execution facts.
//!
//! The stream is a projection of the shared session observations. It never
//! feeds a decision back into the turn: delivery failures are dropped, and a
//! host that did not opt in receives nothing.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use serde::Serialize;
use serde_json::{Map, Value};
use thiserror::Error;
use trogonai_harness_agent::observation::{Event, ModelEnd, Observation, Observer};
use trogonai_harness_contracts::permission::DenialReason;
use trogonai_harness_output::session_event::{SessionEvent, SessionObserver};
use trogonai_harness_tooling::command_admission::HumanApprovalProvenance;
use trogonai_harness_types::{SessionId, ToolCallId, TurnId, WorkId};

use crate::server::SharedWriter;
use crate::wire::HOOK_METHOD;

mod constants;
pub use constants::{MAX_CONTENT_BYTES, VERSION};

/// The `_meta.trogonai.hooks` option was present but malformed.
#[derive(Debug, Error, Clone, Copy, PartialEq, Eq)]
pub enum HookOptionsError {
    /// `hooks` must be an object.
    #[error("hooks must be an object")]
    NotAnObject,
    /// `hooks.captureContent` must be a boolean.
    #[error("hooks.captureContent must be a boolean")]
    CaptureContentNotBoolean,
}

/// The opt-in confirmation sent in the session response.
#[derive(Serialize)]
struct Acknowledgement {
    version: u32,
    #[serde(rename = "captureContent")]
    capture_content: bool,
}

/// Token counts of one model call, as hook events report them.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageFields {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
}

/// Converts a serializable value to JSON. The values used here (strings,
/// numbers, booleans, plain structs and enums) always serialize.
fn val<T: Serialize + ?Sized>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or_default()
}

/// What an opted-in host asked to receive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HookOptions {
    capture_content: bool,
}

impl HookOptions {
    /// Reads `_meta.trogonai.hooks` from session request params; `None` means the
    /// host did not opt in.
    ///
    /// # Errors
    ///
    /// Returns [`HookOptionsError`] when the option is present but malformed.
    pub fn from_params(params: Option<&Value>) -> Result<Option<Self>, HookOptionsError> {
        let Some(hooks) = crate::wire::trogonai::meta_field(params, "hooks") else {
            return Ok(None);
        };
        let Some(hooks) = hooks.as_object() else {
            return Err(HookOptionsError::NotAnObject);
        };
        let capture_content = match hooks.get("captureContent") {
            None => false,
            Some(Value::Bool(flag)) => *flag,
            Some(_) => return Err(HookOptionsError::CaptureContentNotBoolean),
        };
        Ok(Some(Self { capture_content }))
    }

    /// Whether tool arguments, results and error text may be included.
    #[must_use]
    pub const fn capture_content(self) -> bool {
        self.capture_content
    }

    /// The confirmation sent in the session response.
    #[must_use]
    pub fn acknowledgement(self) -> Value {
        val(&Acknowledgement {
            version: VERSION,
            capture_content: self.capture_content,
        })
    }
}

/// The hook setting of the connection's active session.
#[derive(Debug, Default)]
pub struct HookSubscription {
    active: Option<HookOptions>,
    staged: Option<Option<HookOptions>>,
    sequence: Rc<Cell<u64>>,
    rerun: Rc<RefCell<Option<ToolCallId>>>,
}

impl HookSubscription {
    /// Records what a new, load or resume request asked for. It takes effect
    /// only when the request succeeds.
    pub fn stage(&mut self, options: Option<HookOptions>) {
        self.staged = Some(options);
    }

    /// Forgets a staged setting whose request did not succeed.
    pub fn discard_staged(&mut self) {
        self.staged = None;
    }

    /// Makes the staged setting current and returns it.
    pub fn commit(&mut self) -> Option<HookOptions> {
        if let Some(staged) = self.staged.take() {
            self.active = staged;
            self.sequence.set(0);
        }
        self.active
    }

    /// What a turn publishes through, or `None` when the host did not opt in.
    #[must_use]
    pub fn publisher(&self, writer: &SharedWriter) -> Option<HookPublisher> {
        self.active.map(|options| HookPublisher {
            writer: writer.clone(),
            options,
            sequence: Rc::clone(&self.sequence),
            rerun: Rc::clone(&self.rerun),
        })
    }

    /// The observer a turn should publish through, wrapping `inner` so it
    /// still sees every observation. Without hooks it is `inner` unchanged.
    #[must_use]
    pub fn observer(
        &self,
        writer: &SharedWriter,
        inner: Option<Rc<dyn SessionObserver>>,
    ) -> Option<Rc<dyn SessionObserver>> {
        let Some(publisher) = self.publisher(writer) else {
            return inner;
        };
        Some(Rc::new(HookObserver { publisher, inner }))
    }
}

/// Numbers and writes hook notifications for one opted-in session.
#[derive(Clone)]
pub struct HookPublisher {
    writer: SharedWriter,
    options: HookOptions,
    sequence: Rc<Cell<u64>>,
    rerun: Rc<RefCell<Option<ToolCallId>>>,
}

impl HookPublisher {
    /// Names the one call this turn re-executes, or clears it.
    pub fn mark_rerun(&self, call: Option<ToolCallId>) {
        *self.rerun.borrow_mut() = call;
    }

    /// Reports the outcome of making a turn durable. A refused commit is an
    /// error, never accepted work.
    pub fn journal_commit(&self, session_id: &SessionId, turn_id: TurnId, committed: Result<(), &str>) {
        let fields = match committed {
            Ok(()) => Fields::of("journal.commit", self.options),
            Err(reason) => Fields::of("error", self.options)
                .with("source", val(&"journal.commit"))
                .with("reason", val(&reason)),
        };
        self.publish(session_id, turn_id, fields.finish());
    }

    fn publish(&self, session_id: &SessionId, turn_id: TurnId, fields: Map<String, Value>) {
        let seq = self.sequence.get().saturating_add(1);
        self.sequence.set(seq);
        let mut params = Map::new();
        params.insert("version".to_owned(), val(&VERSION));
        params.insert("seq".to_owned(), val(&seq));
        params.insert("sessionId".to_owned(), val(&session_id.as_str()));
        params.insert("turnId".to_owned(), val(&turn_id.get()));
        params.extend(fields);
        let _ = self
            .writer
            .lock()
            .write_notification(HOOK_METHOD, &Value::Object(params));
    }

    /// Announces an MCP call and returns the guard that ends it, as cancelled
    /// when dropped unfinished.
    pub fn mcp_call(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        call_id: &ToolCallId,
        server: &str,
        tool: &str,
    ) -> McpCall {
        let call = McpCall {
            publisher: self.clone(),
            session_id,
            turn_id,
            call_id: call_id.clone(),
            server: server.to_owned(),
            tool: tool.to_owned(),
            ended: false,
        };
        call.publish("mcp.start", None);
        call
    }

    /// Announces that a tool call's permission is being evaluated, and returns
    /// the guard that ends it, as cancelled when dropped unfinished.
    pub fn permission_evaluation(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        call_id: &ToolCallId,
        tool: &str,
    ) -> PermissionEvaluation {
        let scope = Scope {
            publisher: self.clone(),
            session_id,
            turn_id,
        };
        scope.emit(
            Fields::of("permission.start", self.options)
                .with("callId", val(&call_id.as_str()))
                .with("name", val(&tool)),
        );
        PermissionEvaluation {
            scope,
            call_id: call_id.clone(),
            tool: tool.to_owned(),
            ended: false,
        }
    }

    /// Returns the guard that ends the wait on a client's answer to
    /// `request_id`, as cancelled when dropped unfinished. The matching
    /// `wait.start` comes from the session observation.
    pub fn approval_wait(&self, session_id: SessionId, turn_id: TurnId, call_id: &ToolCallId, request_id: u64) -> Wait {
        Wait {
            scope: Scope {
                publisher: self.clone(),
                session_id,
                turn_id,
            },
            call_id: call_id.clone(),
            request_id,
            outcome: WaitOutcome::Cancelled,
        }
    }

    /// Announces a wait on the client's answer to an MCP server's question,
    /// and returns the guard that ends it, as cancelled when dropped
    /// unsettled.
    pub fn input_wait(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        call_id: &ToolCallId,
        input: InputWait<'_>,
    ) -> Wait {
        let scope = Scope {
            publisher: self.clone(),
            session_id,
            turn_id,
        };
        let mut start = scope
            .fields("wait.start")
            .with("kind", val(&input.kind.name()))
            .with("requestId", val(&input.request_id))
            .with("callId", val(&call_id.as_str()))
            .with("server", val(&input.server))
            .content("prompt", input.prompt);
        if let Some(schema) = input.schema_json {
            start = start.content("schemaJson", schema);
        }
        scope.emit(start);
        Wait {
            scope,
            call_id: call_id.clone(),
            request_id: input.request_id,
            outcome: WaitOutcome::Cancelled,
        }
    }

    /// Announces that work was handed to a child session, and returns the
    /// guard that reports how it ended, as cancelled when dropped unfinished.
    pub fn delegation(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        call_id: &ToolCallId,
        child: ChildWork<'_>,
    ) -> Delegation {
        let delegation = Delegation {
            scope: Scope {
                publisher: self.clone(),
                session_id,
                turn_id,
            },
            call_id: call_id.clone(),
            child_session_id: child.session_id.to_owned(),
            work_id: child.work_id.to_owned(),
            operation_id: child.operation_id.to_owned(),
            ended: false,
        };
        delegation.publish(DelegationPhase::Dispatched);
        delegation
    }

    /// Reports a step of a delegation that has no guard of its own.
    pub fn delegation_step(
        &self,
        session_id: SessionId,
        turn_id: TurnId,
        call_id: &ToolCallId,
        child: ChildWork<'_>,
        phase: DelegationPhase,
    ) {
        Delegation {
            scope: Scope {
                publisher: self.clone(),
                session_id,
                turn_id,
            },
            call_id: call_id.clone(),
            child_session_id: child.session_id.to_owned(),
            work_id: child.work_id.to_owned(),
            operation_id: child.operation_id.to_owned(),
            ended: true,
        }
        .publish(phase);
    }

    /// The typed execution observation for one turn of `session_id`.
    #[must_use]
    pub fn observation(&self, session_id: SessionId, turn_id: TurnId) -> Observation {
        Observation::new(Rc::new(TurnHooks {
            publisher: self.clone(),
            session_id,
            turn_id,
        }))
    }
}

/// An MCP call that has been announced and not yet ended.
#[must_use]
pub struct McpCall {
    publisher: HookPublisher,
    session_id: SessionId,
    turn_id: TurnId,
    call_id: ToolCallId,
    server: String,
    tool: String,
    ended: bool,
}

impl McpCall {
    fn publish(&self, kind: &str, status: Option<&str>) {
        let mut fields = Fields::of(kind, self.publisher.options)
            .with("callId", val(&self.call_id.as_str()))
            .with("server", val(&self.server))
            .with("tool", val(&self.tool));
        if let Some(status) = status {
            fields = fields.with("status", val(&status));
        }
        self.publisher.publish(&self.session_id, self.turn_id, fields.finish());
    }

    /// Ends the call with `status`.
    pub fn end(mut self, status: &str) {
        self.ended = true;
        self.publish("mcp.end", Some(status));
    }
}

impl McpCall {
    fn publish_request(&self, request_id: u64, kind: &str) {
        let fields = Fields::of("mcp.request", self.publisher.options)
            .with("callId", val(&self.call_id.as_str()))
            .with("server", val(&self.server))
            .with("tool", val(&self.tool))
            .with("requestId", val(&request_id))
            .with("requestIdKind", val(&kind));
        self.publisher.publish(&self.session_id, self.turn_id, fields.finish());
    }
}

impl trogonai_harness_mcp::runtime::RequestObserver for McpCall {
    fn sent(&self, request_id: u64) {
        self.publish_request(request_id, "jsonrpc");
    }
}

impl crate::mcp_broker::EngineRequestObserver for McpCall {
    fn engine_request(&self, handle: u64) {
        self.publish_request(handle, "engine");
    }
}

impl Drop for McpCall {
    fn drop(&mut self) {
        if !self.ended {
            self.publish("mcp.end", Some("cancelled"));
        }
    }
}

/// How a permission evaluation settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionVerdict {
    /// The call may run, with the approval a person gave it, if any.
    Allowed(HumanApprovalProvenance),
    /// The call may not run.
    Denied(DenialReason),
    /// The evaluation could not be completed.
    Failed,
}

/// How a wait on the client ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitOutcome {
    /// The client allowed the call.
    Accepted,
    /// The client refused the call.
    Denied,
    /// The wait was abandoned before an answer.
    Cancelled,
    /// The client's answer was an error or could not be read.
    Failed,
    /// No answer came before the deadline.
    TimedOut,
}

impl WaitOutcome {
    const fn name(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Denied => "denied",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
        }
    }
}

/// What a wait on the client is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitKind {
    /// A form an MCP server asked the client to fill in.
    McpForm,
    /// A link an MCP server asked the client to open.
    McpUrl,
}

impl WaitKind {
    const fn name(self) -> &'static str {
        match self {
            Self::McpForm => "mcp_form",
            Self::McpUrl => "mcp_url",
        }
    }
}

/// The input an MCP server asked the client for.
#[derive(Debug, Clone, Copy)]
pub struct InputWait<'a> {
    /// Whether it is a form or a link.
    pub kind: WaitKind,
    /// The outbound request that carries the question.
    pub request_id: u64,
    /// The server asking.
    pub server: &'a str,
    /// What the client is shown.
    pub prompt: &'a str,
    /// The schema a form is validated against.
    pub schema_json: Option<&'a str>,
}

/// The child session and durable work a delegation hands off to.
#[derive(Debug, Clone, Copy)]
pub struct ChildWork<'a> {
    /// The child session.
    pub session_id: &'a str,
    /// The durable work the child runs.
    pub work_id: &'a str,
    /// The operation that queued the work.
    pub operation_id: &'a str,
}

/// Where delegated work stands for the delegating turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelegationPhase {
    /// The work was handed to the child.
    Dispatched,
    /// The child finished its work.
    Completed,
    /// The child stopped to be resumed later.
    Yielded,
    /// The child could not do its work.
    Failed,
    /// The work was stopped.
    Cancelled,
    /// The answer to work the child already finished was given again.
    Replayed,
    /// A message for the running child is waiting to be applied.
    FeedbackQueued,
    /// The running child applied a message.
    FeedbackApplied,
    /// The running child could not apply a message.
    FeedbackNotApplied,
}

impl DelegationPhase {
    const fn phase(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Dispatched => "dispatched",
            Self::Yielded => "yielded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Replayed => "replayed",
            Self::FeedbackQueued => "feedback_queued",
            Self::FeedbackApplied => "feedback_applied",
            Self::FeedbackNotApplied => "feedback_not_applied",
        }
    }
}

/// Delegated work that has been dispatched and not yet reported as ended.
#[must_use]
pub struct Delegation {
    scope: Scope,
    call_id: ToolCallId,
    child_session_id: String,
    work_id: String,
    operation_id: String,
    ended: bool,
}

impl Delegation {
    fn publish(&self, phase: DelegationPhase) {
        self.scope.emit(
            self.scope
                .fields("delegation")
                .with("callId", val(&self.call_id.as_str()))
                .with("childSessionId", val(&self.child_session_id))
                .with("workId", val(&self.work_id))
                .with("operationId", val(&self.operation_id))
                .with("phase", val(&phase.phase())),
        );
    }

    /// Reports how the work ended.
    pub fn end(mut self, end: DelegationPhase) {
        self.ended = true;
        self.publish(end);
    }
}

impl Drop for Delegation {
    fn drop(&mut self) {
        if !self.ended {
            self.publish(DelegationPhase::Cancelled);
        }
    }
}

struct Scope {
    publisher: HookPublisher,
    session_id: SessionId,
    turn_id: TurnId,
}

impl Scope {
    fn emit(&self, fields: Fields) {
        self.publisher.publish(&self.session_id, self.turn_id, fields.finish());
    }

    fn fields(&self, kind: &str) -> Fields {
        Fields::of(kind, self.publisher.options)
    }
}

/// A permission evaluation that has started and not yet ended.
#[must_use]
pub struct PermissionEvaluation {
    scope: Scope,
    call_id: ToolCallId,
    tool: String,
    ended: bool,
}

impl PermissionEvaluation {
    fn publish(&self, verdict: Option<PermissionVerdict>) {
        let mut fields = self
            .scope
            .fields("permission.end")
            .with("callId", val(&self.call_id.as_str()))
            .with("name", val(&self.tool));
        fields = match verdict {
            Some(PermissionVerdict::Allowed(approval)) => {
                let fields = fields.with("decision", val(&"allowed"));
                match approval {
                    HumanApprovalProvenance::None => fields,
                    HumanApprovalProvenance::Once => fields.with("approval", val(&"once")),
                    HumanApprovalProvenance::Always => fields.with("approval", val(&"always")),
                }
            }
            Some(PermissionVerdict::Denied(reason)) => fields
                .with("decision", val(&"denied"))
                .with("denial", val(&reason.tag_name())),
            Some(PermissionVerdict::Failed) => fields.with("decision", val(&"failed")),
            None => fields.with("decision", val(&"cancelled")),
        };
        self.scope.emit(fields);
    }

    /// Ends the evaluation with `verdict`.
    pub fn end(mut self, verdict: PermissionVerdict) {
        self.ended = true;
        self.publish(Some(verdict));
    }
}

impl Drop for PermissionEvaluation {
    fn drop(&mut self) {
        if !self.ended {
            self.publish(None);
        }
    }
}

/// A wait on the client's answer, reported as ended when dropped.
#[must_use]
pub struct Wait {
    scope: Scope,
    call_id: ToolCallId,
    request_id: u64,
    outcome: WaitOutcome,
}

impl Wait {
    /// Decides how the wait is reported when it ends. Cancelled until said
    /// otherwise, so a wait abandoned by unwinding still ends.
    pub fn settle(&mut self, outcome: WaitOutcome) {
        self.outcome = outcome;
    }

    /// Ends the wait with `outcome`.
    pub fn end(mut self, outcome: WaitOutcome) {
        self.settle(outcome);
    }
}

impl Drop for Wait {
    fn drop(&mut self) {
        self.scope.emit(
            self.scope
                .fields("wait.end")
                .with("requestId", val(&self.request_id))
                .with("callId", val(&self.call_id.as_str()))
                .with("outcome", val(&self.outcome.name())),
        );
    }
}

struct HookObserver {
    publisher: HookPublisher,
    inner: Option<Rc<dyn SessionObserver>>,
}

impl SessionObserver for HookObserver {
    fn observe(&self, session_id: &SessionId, turn_id: TurnId, event: SessionEvent) {
        if let Some(fields) = project(&event, self.publisher.options, self.publisher.rerun.borrow().as_ref()) {
            self.publisher.publish(session_id, turn_id, fields);
        }
        if let Some(inner) = &self.inner {
            inner.observe(session_id, turn_id, event);
        }
    }
}

struct TurnHooks {
    publisher: HookPublisher,
    session_id: SessionId,
    turn_id: TurnId,
}

impl Observer for TurnHooks {
    fn emit(&self, work: Option<&WorkId>, event: Event) {
        let mut fields = project_typed(&event, self.publisher.options);
        if let Some(work) = work {
            fields.insert("workId".to_owned(), val(&work.as_str()));
        }
        self.publisher.publish(&self.session_id, self.turn_id, fields);
    }
}

struct Fields {
    map: Map<String, Value>,
    capture_content: bool,
    truncated: bool,
}

impl Fields {
    fn of(kind: &str, options: HookOptions) -> Self {
        let mut map = Map::new();
        map.insert("type".to_owned(), val(&kind));
        Self {
            map,
            capture_content: options.capture_content(),
            truncated: false,
        }
    }

    fn with(mut self, name: &str, value: Value) -> Self {
        self.map.insert(name.to_owned(), value);
        self
    }

    fn content(mut self, name: &str, text: &str) -> Self {
        if self.capture_content {
            let kept = trogonai_harness_text::boundary::prefix_by_bytes(text, MAX_CONTENT_BYTES);
            self.truncated |= kept.len() < text.len();
            self.map.insert(name.to_owned(), val(&kept));
        }
        self
    }

    fn finish(mut self) -> Map<String, Value> {
        if self.truncated {
            self.map.insert("truncated".to_owned(), val(&true));
        }
        self.map
    }
}

fn project(event: &SessionEvent, options: HookOptions, rerun: Option<&ToolCallId>) -> Option<Map<String, Value>> {
    let fields = match event {
        SessionEvent::ToolStarted {
            call_id,
            tool_name,
            arguments_json,
        } => {
            let mut fields = Fields::of("tool.start", options)
                .with("callId", val(&call_id.as_str()))
                .with("name", val(&tool_name.as_str()));
            if rerun == Some(call_id) {
                fields = fields.with("rerun", val(&true));
            }
            match arguments_json {
                Some(arguments) => fields.content("argumentsJson", arguments),
                None => fields,
            }
        }
        SessionEvent::ToolFinished {
            call_id,
            outcome,
            result,
        } => {
            let fields = Fields::of("tool.end", options)
                .with("callId", val(&call_id.as_str()))
                .with("outcome", val(&outcome));
            match result {
                Some(result) => fields.content("result", result),
                None => fields,
            }
        }
        SessionEvent::PermissionRequested {
            request_id,
            call_id,
            tool_name,
            arguments_json,
            ..
        } => Fields::of("wait.start", options)
            .with("kind", val(&"approval"))
            .with("requestId", val(&request_id.get()))
            .with("callId", val(&call_id.as_str()))
            .with("name", val(&tool_name.as_str()))
            .content("argumentsJson", arguments_json),
        SessionEvent::TurnPhase { step_id, phase } => Fields::of("step", options)
            .with("stepId", val(&step_id))
            .with("phase", val(&phase)),
        SessionEvent::TokenUsage { tokens } => Fields::of("usage", options).with("tokens", val(&tokens)),
        SessionEvent::Compaction {
            removed_turn_count,
            compaction_count,
            ..
        } => Fields::of("compaction", options)
            .with("removedTurnCount", val(&removed_turn_count))
            .with("compactionCount", val(&compaction_count)),
        SessionEvent::TurnFinished { outcome } => Fields::of("turn.end", options).with("outcome", val(&outcome)),
        SessionEvent::Error { message } => Fields::of("error", options).content("message", message),
        SessionEvent::TextChunk { .. } | SessionEvent::ReasoningChunk { .. } | SessionEvent::ToolOutput { .. } => {
            return None;
        }
    };
    Some(fields.finish())
}

fn project_typed(event: &Event, options: HookOptions) -> Map<String, Value> {
    match event {
        Event::ModelStart { id, purpose, model } => Fields::of("model.start", options)
            .with("modelId", val(&id.get()))
            .with("purpose", val(&purpose.label()))
            .with("model", val(&model)),
        Event::ModelEnd { id, end } => {
            let fields = Fields::of("model.end", options).with("modelId", val(&id.get()));
            match end {
                ModelEnd::Completed {
                    finish_reason,
                    usage,
                    tool_call_ids,
                } => fields
                    .with("outcome", val(&"completed"))
                    .with("finishReason", val(&finish_reason))
                    .with(
                        "usage",
                        val(&UsageFields {
                            input_tokens: usage.input_tokens,
                            output_tokens: usage.output_tokens,
                            cache_read_tokens: usage.cache_read_tokens,
                            cache_write_tokens: usage.cache_write_tokens,
                            reasoning_tokens: usage.reasoning_tokens,
                        }),
                    )
                    .with(
                        "toolCallIds",
                        val(&tool_call_ids.iter().map(ToolCallId::as_str).collect::<Vec<_>>()),
                    ),
                ModelEnd::Failed { reason } => fields.with("outcome", val(&"failed")).with("reason", val(&reason)),
                ModelEnd::Cancelled => fields.with("outcome", val(&"cancelled")),
            }
        }
        Event::ToolResult {
            call_id,
            tool_name,
            status,
            output,
        } => Fields::of("tool.result", options)
            .with("callId", val(&call_id.as_str()))
            .with("name", val(&tool_name.as_str()))
            .with("status", val(&status))
            .content("result", output),
    }
    .finish()
}

#[cfg(test)]
mod tests;
