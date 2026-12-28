//! What a running turn reaches the client through.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use thiserror::Error;
use trogonai_harness_agent::finalization::PromptOutcome;
use trogonai_harness_agent::tool_contracts::ToolExecutionResult;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::trace_log;
use trogonai_harness_output::session_event::{SessionEvent, TextOrigin};
use trogonai_harness_tooling::is_provider_search_alias;
use trogonai_harness_tooling::label::{web_fetch_progress_label, web_search_progress_label};
use trogonai_harness_tooling::registry::Registry;
use trogonai_harness_types::lifecycle::ToolOutcome;
use trogonai_harness_types::recovery::RouteRecoveryStatus;
use trogonai_harness_types::{ModeId, SessionId, ToolCall, ToolCallId, WebFetchProgress, WebSearchProgress};
use trogonai_harness_workspace::StatuslineIdentityRuntime;

use crate::jsonrpc::ProviderFailure;
use crate::prompt::input::ParsedPromptInput;
use crate::prompt::progress::in_progress;
use crate::prompt::tool_identity_record::ToolIdentity;
use crate::prompt::tool_kind::provider_terminal_status;
use crate::prompt::tool_title::describe_tool_title;
use crate::prompt::tool_update::tool_update_content_text;
use crate::prompt_seam::{PromptHandles, PromptRequest};
use crate::tool_call_presentation::{describe_tool_call, is_internal_tool_name, still_running_text};
use crate::wire::{self, StopReason, ToolCallMeta, ToolCallStatus, Update, generate_message_id};

/// Which logical message stream a chunk belongs to.
///
/// Assistant and operational text share one buffer but not one identifier: switching kinds
/// starts a new message id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AgentMessageKind {
    /// What the model is saying.
    Assistant,
    /// What the runtime or the transport is saying alongside it.
    Operational,
}

/// Where an announced tool-call card stands.
///
/// A card is open until ACP sends its final update; a provider-executed search waits for its
/// terminal lifecycle event instead of a tool result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolCallCard {
    /// Announced, with its final update still to come.
    Open,
    /// A provider search announced, waiting for its terminal lifecycle event.
    AwaitingProviderTerminal,
    /// The final update was sent.
    Finished,
}

/// The message id buffer reused until the logical kind changes or a tool call
/// ends the message.
struct MessageIdState {
    id: String,
    kind: Option<AgentMessageKind>,
    /// The thought being streamed, until text of either kind interrupts it.
    /// Kept apart from `kind` so a thought does not split the text around it
    /// into two messages.
    thought: Option<String>,
}

impl MessageIdState {
    fn new() -> Self {
        Self {
            id: String::new(),
            kind: None,
            thought: None,
        }
    }

    fn thought_id(&mut self, entropy: &dyn trogonai_harness_host::Entropy) -> String {
        self.thought.get_or_insert_with(|| generate_message_id(entropy)).clone()
    }

    fn id_for(&mut self, kind: AgentMessageKind, entropy: &dyn trogonai_harness_host::Entropy) -> String {
        self.thought = None;
        if self.kind != Some(kind) {
            self.id = generate_message_id(entropy);
            self.kind = Some(kind);
        }
        self.id.clone()
    }

    /// Ends the message and thought being streamed, so the next chunk of
    /// either starts a new one.
    fn end_message(&mut self) {
        self.kind = None;
        self.thought = None;
    }
}

/// Why a frame did not reach the client.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SendError {
    /// A caller handed in something that is not a session update.
    #[error("the session update is not valid json: {0}")]
    MalformedUpdate(String),
    /// The connection would not take the frame.
    #[error("the connection refused the frame: {0}")]
    Refused(String),
}

/// What the turn was dispatched under, held apart from the session it runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedTurnPolicy {
    /// The mode the turn runs in.
    pub mode: ModeId,
    /// The permission policy the turn asks under.
    pub permission_mode: PermissionMode,
}

impl CapturedTurnPolicy {
    /// What a turn started now would run under, from the session's settings.
    #[must_use]
    pub fn from_settings(settings: &crate::active_session::SessionSettings) -> Self {
        Self {
            mode: settings.mode.clone(),
            permission_mode: settings.permission_mode,
        }
    }

    /// What `startPrompt` read off the session the moment the turn began.
    #[must_use]
    pub fn captured_from(request: &PromptRequest) -> Self {
        Self {
            mode: request.mode.clone(),
            permission_mode: request.permission_mode,
        }
    }
}

/// One turn, and everything it says to the client while it runs.
pub struct AcpContext<Transport> {
    pub(super) active_registry: Option<Registry>,
    pub(super) native_mcp_admission: Option<Arc<dyn trogonai_harness_mcp::runtime::DynamicToolAdmission>>,
    /// What code-mode programs browse the session's catalogue through, set
    /// with `native_mcp_admission` and for the same sessions.
    pub(super) native_mcp_directory: Option<Arc<dyn trogonai_harness_mcp::runtime::DynamicToolDirectory>>,
    pub(super) mcp_advertisement: super::mcp_catalog::StepMcpAdvertisement,
    turn: trogonai_harness_types::SourcedTurn,
    source_tool_results: RefCell<HashMap<ToolCallId, String>>,
    /// The connection the turn writes to and reads the session from.
    handles: PromptHandles<Transport>,
    /// What the turn was dispatched under.
    captured: CapturedTurnPolicy,
    /// Calls already announced as pending, so a call keeps the one identifier
    /// it was given from permission review through to its result.
    published_tool_calls: RefCell<HashMap<ToolCallId, ToolCallCard>>,
    /// Shell calls that returned while their command was still running, by the
    /// session that keeps the command. Their cards stay in progress until a
    /// later call in this turn sees the command end, or the turn ends.
    running_shell_cards: RefCell<HashMap<String, Vec<ToolCallId>>>,
    /// The message id reused until the logical kind changes or a tool call
    /// ends the message. Shared with every [`Self::detached_in_message`]
    /// copy, since a chunk sent through one continues the message another
    /// began.
    message_id: Rc<RefCell<MessageIdState>>,
    /// How the turn will end unless something changes it.
    stop_reason: StopReason,
    /// The loop knows why a turn stopped before its presentation collapses that reason into Failed.
    recorded_stop: Option<PromptOutcome>,
    /// Workspace path and git branch labels for subagent status rendering.
    statusline_identity: RefCell<StatuslineIdentityRuntime>,
    /// The prompt this turn is answering, kept for recovery checkpoint retention.
    pub(crate) current_prompt_input: RefCell<Option<std::rc::Rc<std::cell::RefCell<ParsedPromptInput>>>>,
    /// The `subagent` call whose child this context speaks for, when it is
    /// not the root turn's own.
    delegating_call: Option<ToolCallId>,
    /// That call's span, when the parent's turn reports telemetry: the
    /// parent of the child's turns.
    delegating_span: Option<trogonai_harness_telemetry::SpanContext>,
}

impl<Transport> AcpContext<Transport> {
    /// A turn about to start against `handles`.
    #[must_use]
    pub fn new(handles: PromptHandles<Transport>, captured: CapturedTurnPolicy) -> Self {
        Self::with_message_state(handles, captured, Rc::new(RefCell::new(MessageIdState::new())))
    }

    fn with_message_state(
        handles: PromptHandles<Transport>,
        captured: CapturedTurnPolicy,
        message_id: Rc<RefCell<MessageIdState>>,
    ) -> Self {
        let files = Arc::clone(&handles.host.files);
        Self {
            active_registry: None,
            native_mcp_admission: None,
            native_mcp_directory: None,
            mcp_advertisement: super::mcp_catalog::StepMcpAdvertisement::default(),
            turn: trogonai_harness_types::SourcedTurn::process(trogonai_harness_types::TurnId::new(0)),
            source_tool_results: RefCell::new(HashMap::new()),
            handles,
            captured,
            published_tool_calls: RefCell::new(HashMap::new()),
            running_shell_cards: RefCell::new(HashMap::new()),
            message_id,
            stop_reason: StopReason::EndTurn,
            recorded_stop: None,
            statusline_identity: RefCell::new(StatuslineIdentityRuntime::new(files, true)),
            current_prompt_input: RefCell::new(None),
            delegating_call: None,
            delegating_span: None,
        }
    }

    /// Speaks for the child that the `subagent` call `parent` delegated to.
    ///
    /// A child's calls are announced in the root's session under the root's
    /// session id, so the delegating call is the only thing a client can file
    /// them under.
    #[must_use]
    pub(crate) fn delegated_by(mut self, parent: ToolCallId) -> Self {
        self.delegating_call = Some(parent);
        self
    }

    /// The `subagent` call this context's child was delegated by, if any.
    #[must_use]
    pub(crate) const fn delegating_call(&self) -> Option<&ToolCallId> {
        self.delegating_call.as_ref()
    }

    /// Records the delegating call's span, for the child's turns to hang from.
    #[must_use]
    pub(crate) const fn with_delegating_span(mut self, span: Option<trogonai_harness_telemetry::SpanContext>) -> Self {
        self.delegating_span = span;
        self
    }

    /// The telemetry this context's child reports through, when the host
    /// reports anything and the delegating call has a span.
    #[must_use]
    pub(crate) fn child_telemetry(
        &self,
        child: Option<&trogonai_harness_types::SessionId>,
    ) -> Option<trogonai_harness_agent::turn_telemetry::ChildTelemetry> {
        let parent = self.delegating_span?;
        let handles = self.handles();
        let sink = handles.host.telemetry.as_ref()?;
        Some(trogonai_harness_agent::turn_telemetry::ChildTelemetry::new(
            std::sync::Arc::clone(sink),
            std::sync::Arc::clone(&handles.host.entropy),
            std::sync::Arc::clone(&handles.host.clock),
            child.cloned(),
            parent,
        ))
    }

    pub(crate) fn with_active_tools(mut self, tools: &super::host_tools::ActiveToolSet) -> Self
    where
        Transport: 'static,
    {
        self.active_registry = Some(tools.registry.clone());
        if tools
            .native_mcp
            .as_ref()
            .is_some_and(|mcp| mcp.is_same(&self.handles.session.mcp))
        {
            let catalog = Arc::new(super::mcp_catalog::SessionMcpCatalog::new(
                self.handles.clone(),
                self.captured.clone(),
            ));
            self.native_mcp_directory = Some(Arc::new(super::mcp_catalog::SessionMcpDirectory::new(Arc::clone(
                &catalog,
            ))));
            self.native_mcp_admission = Some(catalog);
        }
        self
    }

    pub(super) fn detached(&self) -> Self {
        self.copy_with_message_state(Rc::new(RefCell::new(MessageIdState::new())))
    }

    /// A detached copy that continues this turn's message rather than
    /// starting its own, for text streamed through a copy.
    pub(super) fn detached_in_message(&self) -> Self {
        self.copy_with_message_state(Rc::clone(&self.message_id))
    }

    fn copy_with_message_state(&self, message_id: Rc<RefCell<MessageIdState>>) -> Self {
        let mut detached =
            Self::with_message_state(self.handles.clone(), self.captured.clone(), message_id).with_turn(self.turn);
        detached.active_registry = self.active_registry.clone();
        detached.native_mcp_admission = self.native_mcp_admission.clone();
        detached.native_mcp_directory = self.native_mcp_directory.clone();
        detached.mcp_advertisement = self.mcp_advertisement.clone();
        detached.delegating_call = self.delegating_call.clone();
        detached.delegating_span = self.delegating_span;
        detached
    }

    /// Associates source observations with the runtime's queued turn.
    #[must_use]
    pub fn with_turn(mut self, turn: trogonai_harness_types::SourcedTurn) -> Self {
        self.turn = turn;
        self
    }

    /// The runtime turn identity shared by detached surface adapters.
    #[must_use]
    pub const fn turn_id(&self) -> trogonai_harness_types::TurnId {
        self.turn.id()
    }

    /// Where the turn's number came from, which decides whether an MCP call's key names the run.
    #[must_use]
    pub const fn turn_source(&self) -> trogonai_harness_types::TurnSource {
        self.turn.source()
    }

    pub(super) fn retain_tool_result(&self, call_id: &ToolCallId, result: &str) {
        if self.handles.observation.is_none() {
            return;
        }
        self.source_tool_results
            .borrow_mut()
            .insert(call_id.clone(), result.to_owned());
    }

    /// Publishes source data before any consumer formats or redacts it.
    pub fn observe(&self, event: SessionEvent) {
        if let Some(observer) = &self.handles.observation {
            observer.observe(self.session_id(), self.turn.id(), event);
        }
    }

    pub(super) fn send_observed_update(
        &self,
        event: SessionEvent,
        presentation: super::session_event::Presentation<'_>,
    ) -> Result<(), SendError> {
        // Hosted clients consume typed errors. Runtime text may quote an upstream response body.
        if matches!(
            event,
            SessionEvent::TextChunk {
                origin: TextOrigin::Operational,
                ..
            }
        ) && self.handles.connection.borrow().hosted.is_some()
        {
            return Ok(());
        }
        if self.handles.observation.is_some() {
            self.observe(event.clone());
        }
        super::session_event::project(&event, &presentation, |update| self.send(update)).unwrap_or(Ok(()))
    }

    /// Refreshes workspace and branch labels before subagent status is rendered.
    #[allow(clippy::await_holding_refcell_ref)]
    pub async fn refresh_statusline_identity(&self, workspace_root: &str) {
        let _ = self.statusline_identity.borrow_mut().refresh(workspace_root).await;
    }

    /// The cached workspace and branch labels for this turn.
    pub(crate) fn statusline_identity(&self) -> &RefCell<StatuslineIdentityRuntime> {
        &self.statusline_identity
    }

    /// The message id for assistant text in this turn.
    #[must_use]
    pub fn assistant_message_id(&self) -> String {
        self.message_id
            .borrow_mut()
            .id_for(AgentMessageKind::Assistant, self.handles.host.entropy.as_ref())
    }

    /// The message id for operational text in this turn.
    #[must_use]
    pub fn operational_message_id(&self) -> String {
        self.message_id
            .borrow_mut()
            .id_for(AgentMessageKind::Operational, self.handles.host.entropy.as_ref())
    }

    /// The message id for the thought the model is streaming in this turn.
    #[must_use]
    pub fn thought_message_id(&self) -> String {
        self.message_id
            .borrow_mut()
            .thought_id(self.handles.host.entropy.as_ref())
    }

    /// The connection the turn runs on.
    #[must_use]
    pub const fn handles(&self) -> &PromptHandles<Transport> {
        &self.handles
    }

    /// What the turn was dispatched under.
    #[must_use]
    pub const fn captured(&self) -> &CapturedTurnPolicy {
        &self.captured
    }

    /// The session every frame from this turn is addressed to.
    #[must_use]
    pub const fn session_id(&self) -> &SessionId {
        &self.handles.session.session_id
    }

    /// How the turn will end as things stand.
    #[must_use]
    pub const fn stop_reason(&self) -> StopReason {
        match self.recorded_stop {
            Some(PromptOutcome::StepLimit) => StopReason::MaxModelTurns,
            Some(PromptOutcome::TokenLimit | PromptOutcome::ProviderLength) => StopReason::MaxOutputTokens,
            Some(PromptOutcome::ContentFilter) => StopReason::Refused,
            _ => self.stop_reason,
        }
    }

    /// Records how the turn is going to end.
    pub const fn set_stop_reason(&mut self, reason: StopReason) {
        self.stop_reason = reason;
    }

    /// Ends this copy the way `turn` is ending, provider failure included, so
    /// what it keeps about the prompt matches what the client was told.
    pub(crate) const fn take_ending_of(&mut self, turn: &Self) {
        self.stop_reason = turn.stop_reason;
        self.recorded_stop = turn.recorded_stop;
    }

    /// Keeps the same ending for the live response and for replay.
    pub const fn record_stop(&mut self, outcome: PromptOutcome) {
        self.recorded_stop = Some(outcome);
    }

    /// How the model provider failed the turn, when that is why it stopped.
    #[must_use]
    pub const fn provider_failure(&self) -> Option<ProviderFailure> {
        match self.recorded_stop {
            Some(outcome) => provider_failure_of(outcome),
            None => None,
        }
    }

    pub(super) const fn failure_message(&self) -> &'static str {
        match self.recorded_stop {
            Some(PromptOutcome::StepLimit) => "The turn reached its step limit.",
            Some(PromptOutcome::TokenLimit | PromptOutcome::ProviderLength) => "The turn reached its token limit.",
            Some(PromptOutcome::ContentFilter) => "The model declined the request.",
            _ => "The turn could not complete. Retry the request or select another model.",
        }
    }

    /// The tools this turn may advertise and name.
    #[must_use]
    pub fn tool_registry(&self) -> &Registry {
        self.active_registry
            .as_ref()
            .unwrap_or_else(|| self.handles.cfg.active_tools())
    }

    /// Whether this call has already been announced to the client.
    #[must_use]
    pub fn has_published(&self, tool_call_id: &ToolCallId) -> bool {
        self.published_tool_calls.borrow().contains_key(tool_call_id)
    }

    /// The server and tool a call the registry does not know was published
    /// under, kept so `session/load` can replay it before that server
    /// reconnects.
    fn live_mcp_identity(&self, call: &ToolCall) -> Option<ToolIdentity> {
        if self.tool_registry().get(&call.name).is_some() {
            return None;
        }
        let identity = {
            let facts = self.handles.session.mcp.facts();
            let (server, tool) = facts.catalog.as_ref()?.published_tool(call.name.as_str())?;
            ToolIdentity::published(&server.identity.name, tool)
        };
        let noted = self
            .handles
            .session
            .tool_identity_record
            .borrow_mut()
            .note(call.name.as_str(), identity.clone());
        if let Err(error) = noted {
            trace_log!(
                self.handles.host.tracer,
                "acp",
                "tool identity not recorded for replay tool={} err={error}",
                call.name
            );
        }
        Some(identity)
    }

    /// Announces a tool call to the client as pending, once.
    ///
    /// A call already announced is not announced again and its id is returned
    /// unchanged, which is what makes this safe to call from every path that
    /// might be the first to mention a call.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] when the frame does not reach the client. The
    /// call is recorded as published only once the frame has gone.
    pub fn send_tool_call_pending(&mut self, call: &ToolCall) -> Result<ToolCallId, SendError> {
        if self.published_tool_calls.borrow().contains_key(&call.id) {
            return Ok(call.id.clone());
        }

        let identity = self.live_mcp_identity(call);
        let (title, meta) = match &identity {
            Some(identity) => {
                let (title, meta) = describe_tool_call(self.tool_registry(), call, Some(identity));
                (title, Some(meta))
            }
            None => (describe_tool_title(self.tool_registry(), call), None),
        };
        let meta = match &self.delegating_call {
            Some(parent) => Some(
                meta.unwrap_or_else(|| ToolCallMeta::native(is_internal_tool_name(call.name.as_str())))
                    .delegated_by(parent.clone()),
            ),
            None => meta,
        };
        self.send_observed_update(
            SessionEvent::ToolStarted {
                call_id: call.id.clone(),
                tool_name: call.name.clone(),
                arguments_json: Some(call.arguments_json.clone()),
            },
            super::session_event::Presentation {
                tool_title: &title,
                tool_meta: meta.as_ref(),
                ..Default::default()
            },
        )?;
        // The text after a call is a message of its own.
        self.message_id.borrow_mut().end_message();
        self.published_tool_calls.borrow_mut().insert(
            call.id.clone(),
            if is_provider_search_alias(call.name.as_str()) {
                ToolCallCard::AwaitingProviderTerminal
            } else {
                ToolCallCard::Open
            },
        );
        Ok(call.id.clone())
    }

    /// Sends the terminal update a provider-executed search still owes.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] when the frame does not reach the client.
    pub fn send_provider_terminal(
        &mut self,
        tool_call_id: &ToolCallId,
        outcome: &ToolOutcome,
    ) -> Result<(), SendError> {
        let card = self.published_tool_calls.borrow().get(tool_call_id).copied();
        if card != Some(ToolCallCard::AwaitingProviderTerminal) {
            return Ok(());
        }
        let Some(status) = provider_terminal_status(outcome.kind) else {
            return Ok(());
        };
        match status {
            ToolCallStatus::Completed => {
                self.send_tool_call_completed_with_command_result(tool_call_id, Some("Web search completed"), None)?
            }
            ToolCallStatus::Failed => {
                self.send_tool_call_error_with_command_result(tool_call_id, "Web search failed", None)?
            }
            ToolCallStatus::Pending | ToolCallStatus::InProgress => {
                unreachable!("provider terminal status is only completed or failed")
            }
        }
        Ok(())
    }

    /// Whether a card was announced for this call and has not had its final
    /// update yet.
    pub(crate) fn tool_call_card_open(&self, tool_call_id: &ToolCallId) -> bool {
        self.published_tool_calls
            .borrow()
            .get(tool_call_id)
            .is_some_and(|card| *card != ToolCallCard::Finished)
    }

    fn final_update_sent(&self, tool_call_id: &ToolCallId) -> bool {
        self.published_tool_calls.borrow().get(tool_call_id) == Some(&ToolCallCard::Finished)
    }

    fn mark_card_finished(&self, tool_call_id: &ToolCallId) {
        if let Some(card) = self.published_tool_calls.borrow_mut().get_mut(tool_call_id) {
            *card = ToolCallCard::Finished;
        }
    }

    /// Shows a shell call whose command is still running under `session` as
    /// in progress, with `text`, and keeps its card open until the command's
    /// end is seen.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] when the frame does not reach the client.
    pub(super) fn hold_running_shell_card(
        &self,
        tool_call_id: &ToolCallId,
        session: String,
        text: &str,
    ) -> Result<(), SendError> {
        self.send_tool_call_progress_text(tool_call_id, Some(text))?;
        self.running_shell_cards
            .borrow_mut()
            .entry(session)
            .or_default()
            .push(tool_call_id.clone());
        Ok(())
    }

    /// Finishes the cards of earlier shell calls whose command, kept by
    /// `session`, has now ended, with what the call that saw it end shows.
    pub(super) fn release_running_shell_cards(&self, session: &str, failed: bool, text: &str) {
        let Some(held) = self.running_shell_cards.borrow_mut().remove(session) else {
            return;
        };
        for id in held {
            let _ = if failed {
                self.send_tool_call_error(&id, text)
            } else {
                self.send_tool_call_completed_with_command_result(&id, Some(text), None)
            };
        }
    }

    /// Sends a final update for every announced card that never got one.
    ///
    /// A cancel can stop a step before some of its calls run, and a failed or paused turn can
    /// end with a provider search still announced, so the turn's end is the last point where
    /// the client can learn that. A card that cannot be told is left open. A shell call whose
    /// command is still running ran as asked, so its card completes saying where the command
    /// keeps running; every other card fails with `text`.
    pub fn finish_open_tool_calls(&self, text: &str) {
        let running: Vec<(String, Vec<ToolCallId>)> = self.running_shell_cards.borrow_mut().drain().collect();
        for (session, held) in running {
            let still_running = still_running_text(&session);
            for id in held {
                let _ = self.send_tool_call_completed_with_command_result(&id, Some(&still_running), None);
            }
        }
        let open: Vec<ToolCallId> = self
            .published_tool_calls
            .borrow()
            .iter()
            .filter(|(_, card)| **card != ToolCallCard::Finished)
            .map(|(id, _)| id.clone())
            .collect();
        for id in open {
            if let Err(error) = self.send_tool_call_error(&id, text) {
                trace_log!(
                    self.handles.host.tracer,
                    "acp",
                    "tool call card left open call_id={id} err={error}"
                );
            }
        }
    }

    /// Sends one update, in the revision this connection settled on.
    ///
    /// # Errors
    ///
    /// Returns [`SendError::MalformedUpdate`] when a member the update carries
    /// as JSON is not JSON, and [`SendError::Refused`] when the connection
    /// would not take it.
    pub fn send(&self, update: &Update<'_>) -> Result<(), SendError> {
        if matches!(update, Update::ModelRecovery { .. } | Update::Notice { .. })
            && self.handles.connection.borrow().hosted.is_some()
        {
            return Ok(());
        }
        let version = self.handles.connection.borrow().protocol_version;
        let params: serde_json::Value =
            serde_json::from_str(&wire::session_update(version, self.session_id().as_str(), update))
                .map_err(|error| SendError::MalformedUpdate(error.to_string()))?;
        self.handles
            .writer
            .lock()
            .write_notification("session/update", &params)
            .map_err(SendError::Refused)
    }

    /// Sends one chunk of what the model is saying.
    ///
    /// The escape sequences a terminal would have rendered are stripped: a
    /// client draws this text itself and would otherwise show the codes.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] when the frame does not reach the client.
    pub fn send_agent_text(&self, message_id: &str, text: &str) -> Result<(), SendError> {
        let origin = if self.message_id.borrow().kind == Some(AgentMessageKind::Operational) {
            TextOrigin::Operational
        } else {
            TextOrigin::Assistant
        };
        self.send_observed_update(
            SessionEvent::TextChunk {
                origin,
                text: text.to_owned(),
            },
            super::session_event::Presentation {
                message_id,
                ..Default::default()
            },
        )
    }

    /// Tells the client the turn is retrying its provider route.
    ///
    /// The `durable` flag on the frame says whether this session has a log to
    /// write to, so a client can tell a recovery it will find recorded from
    /// one that lives only in this connection. It is read from the log's own
    /// presence rather than awaited on the lock a commit may be holding.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] when the frame does not reach the client.
    pub fn send_model_recovery_status(&self, status: &RouteRecoveryStatus) -> Result<(), SendError> {
        self.send(&Update::ModelRecovery {
            status: Some(status),
            durable: self.handles.session.log.is_writable(),
        })
    }

    /// Tells the client the turn is no longer stuck on its provider route.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] when the frame does not reach the client.
    pub fn clear_model_recovery_status(&self) -> Result<(), SendError> {
        self.send(&Update::ModelRecovery {
            status: None,
            durable: false,
        })
    }

    /// Reports what a running tool call has produced so far.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] when the frame does not reach the client.
    pub fn send_tool_call_progress_text(&self, tool_call_id: &ToolCallId, text: Option<&str>) -> Result<(), SendError> {
        self.send_observed_update(
            SessionEvent::ToolOutput {
                call_id: Some(tool_call_id.clone()),
                text: text.map(str::to_owned),
            },
            super::session_event::Presentation::default(),
        )
    }

    /// Reports how far a web search has got.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] when the frame does not reach the client.
    pub fn send_web_search_progress(
        &self,
        tool_call_id: &ToolCallId,
        progress: &WebSearchProgress,
    ) -> Result<(), SendError> {
        self.send(&in_progress(
            tool_call_id.as_str(),
            &web_search_progress_label(progress),
        ))
    }

    /// Reports how far a page fetch has got.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] when the frame does not reach the client.
    pub fn send_web_fetch_progress(
        &self,
        tool_call_id: &ToolCallId,
        progress: &WebFetchProgress,
    ) -> Result<(), SendError> {
        self.send(&in_progress(tool_call_id.as_str(), &web_fetch_progress_label(progress)))
    }

    /// Says a tool call finished, with whatever record of a command it ran.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] when the frame does not reach the client.
    pub fn send_tool_call_completed_with_command_result(
        &self,
        tool_call_id: &ToolCallId,
        result_text: Option<&str>,
        command_result_json: Option<&str>,
    ) -> Result<(), SendError> {
        let result = self
            .source_tool_results
            .borrow_mut()
            .remove(tool_call_id)
            .or_else(|| result_text.map(str::to_owned));
        self.send_observed_update(
            SessionEvent::ToolFinished {
                call_id: tool_call_id.clone(),
                outcome: trogonai_harness_types::ToolOutcomeKind::Completed,
                result,
            },
            super::session_event::Presentation {
                command_result_json,
                tool_result: result_text.into(),
                ..Default::default()
            },
        )?;
        self.mark_card_finished(tool_call_id);
        Ok(())
    }

    /// Says a tool call failed.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] when the frame does not reach the client.
    pub fn send_tool_call_error(&self, tool_call_id: &ToolCallId, error_text: &str) -> Result<(), SendError> {
        self.send_tool_call_error_with_command_result(tool_call_id, error_text, None)
    }

    /// Says a tool call failed, with whatever record of a command it ran.
    ///
    /// # Errors
    ///
    /// Returns [`SendError`] when the frame does not reach the client.
    pub fn send_tool_call_error_with_command_result(
        &self,
        tool_call_id: &ToolCallId,
        error_text: &str,
        command_result_json: Option<&str>,
    ) -> Result<(), SendError> {
        self.send_tool_call_error_with_outcome(
            tool_call_id,
            error_text,
            command_result_json,
            trogonai_harness_types::ToolOutcomeKind::Failed,
        )
    }

    /// Says a tool call ended without succeeding, as `outcome` says it ended.
    pub(super) fn send_tool_call_error_with_outcome(
        &self,
        tool_call_id: &ToolCallId,
        error_text: &str,
        command_result_json: Option<&str>,
        outcome: trogonai_harness_types::ToolOutcomeKind,
    ) -> Result<(), SendError> {
        let result = self
            .source_tool_results
            .borrow_mut()
            .remove(tool_call_id)
            .unwrap_or_else(|| error_text.to_owned());
        self.send_observed_update(
            SessionEvent::ToolFinished {
                call_id: tool_call_id.clone(),
                outcome,
                result: Some(result),
            },
            super::session_event::Presentation {
                command_result_json,
                tool_result: super::session_event::ToolResult::Text(error_text),
                ..Default::default()
            },
        )?;
        self.mark_card_finished(tool_call_id);
        Ok(())
    }

    /// Shows a call that was refused as a call that failed.
    ///
    /// A refusal has to be announced before it can be shown as failed, because a client that
    /// was never told about the call has nothing to mark; a call it could not announce is still
    /// reported, under a name that says as much, so the reason a call did not run reaches the
    /// person either way.
    ///
    /// Nothing is returned: this is the last thing said about a call that is
    /// not going to run, so a frame that does not arrive leaves nothing for a
    /// caller to do differently.
    pub fn record_tool_call_failed(&mut self, call: &ToolCall, model_output: &str, command_result_json: Option<&str>) {
        let tool_call_id = self
            .send_tool_call_pending(call)
            .unwrap_or_else(|_| unannounced_tool_call_id());
        let result = ToolExecutionResult::failure(model_output);
        self.retain_tool_result(&tool_call_id, model_output);
        let shown = tool_update_content_text(&result, &self.handles.host.tracer);
        let _ = self.send_tool_call_error_with_command_result(&tool_call_id, shown, command_result_json);
    }

    /// Announces a rejected call as pending, then publishes the failure update.
    pub fn record_tool_call_rejected(
        &mut self,
        call: &ToolCall,
        model_output: &str,
        command_result_json: Option<&str>,
    ) {
        self.record_tool_call_rejection(
            call,
            model_output,
            command_result_json,
            trogonai_harness_types::ToolOutcomeKind::Failed,
        );
    }

    pub(super) fn record_tool_call_denied(
        &mut self,
        call: &ToolCall,
        model_output: &str,
        command_result_json: Option<&str>,
    ) {
        self.record_tool_call_rejection(
            call,
            model_output,
            command_result_json,
            trogonai_harness_types::ToolOutcomeKind::Denied,
        );
    }

    fn record_tool_call_rejection(
        &mut self,
        call: &ToolCall,
        model_output: &str,
        command_result_json: Option<&str>,
        outcome: trogonai_harness_types::ToolOutcomeKind,
    ) {
        if self.final_update_sent(&call.id) {
            return;
        }
        let tool_call_id = self
            .send_tool_call_pending(call)
            .unwrap_or_else(|_| unannounced_tool_call_id());
        let result = ToolExecutionResult::failure(model_output);
        self.retain_tool_result(&tool_call_id, model_output);
        let shown = tool_update_content_text(&result, &self.handles.host.tracer);
        let _ = self.send_tool_call_error_with_outcome(&tool_call_id, shown, command_result_json, outcome);
    }
}

/// What a call is called when it could not be announced under its own name.
pub(crate) fn unannounced_tool_call_id() -> ToolCallId {
    const { ToolCallId::from_static("call_unknown") }
}

/// How the model provider failed a turn that stopped as `outcome`, when it did.
///
/// Every outcome is named, so one added to the trace is decided here rather
/// than silently reported as the model refusing.
const fn provider_failure_of(outcome: PromptOutcome) -> Option<ProviderFailure> {
    match outcome {
        PromptOutcome::HttpError => Some(ProviderFailure::HttpError),
        PromptOutcome::ProviderError => Some(ProviderFailure::ProviderError),
        PromptOutcome::ProviderOutcomeUnknown => Some(ProviderFailure::OutcomeUnknown),
        PromptOutcome::StreamInterrupted => Some(ProviderFailure::StreamInterrupted),
        PromptOutcome::RecoveryStalled => Some(ProviderFailure::RecoveryStalled),
        // A route recovery can stop after a content-filter refusal, so it is
        // not known to be the provider's failure.
        PromptOutcome::RouteRecoveryStopped
        | PromptOutcome::Assistant
        | PromptOutcome::Background
        | PromptOutcome::Cancelled
        | PromptOutcome::ContentFilter
        | PromptOutcome::DuplicateToolIdentity
        | PromptOutcome::EmptyResponse
        | PromptOutcome::ToolProgressStalled
        | PromptOutcome::LiveOperationWaitExceeded
        | PromptOutcome::Error
        | PromptOutcome::Interrupted
        | PromptOutcome::InvalidToolFinish
        | PromptOutcome::MalformedProviderResult
        | PromptOutcome::MalformedProviderToolArguments
        | PromptOutcome::MalformedToolIdentity
        | PromptOutcome::PermissionRecoveryFallback
        | PromptOutcome::ProviderLength
        | PromptOutcome::RecoveryPaused
        | PromptOutcome::RequiredVisionCallMissing
        | PromptOutcome::StepLimit
        | PromptOutcome::TokenLimit
        | PromptOutcome::ReportDue
        | PromptOutcome::TerminalValidationRetry
        | PromptOutcome::SteeringHandoff
        | PromptOutcome::UnstorableToolIdentity
        | PromptOutcome::ContractUnmet => None,
    }
}

#[cfg(test)]
mod tests;
