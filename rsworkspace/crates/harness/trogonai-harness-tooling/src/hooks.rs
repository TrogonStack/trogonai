//! The hook registry and the dispatchers that drive it.

use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_contracts::{
    AttentionRequiredHandler, AttentionRequiredInput, DuplicateHandlerName, HandlerError, HandlerName, Hook, HookKind,
    Invocation, MAX_HOOK_ARGUMENTS_JSON_BYTES, MAX_HOOK_CONTEXT_BYTES, MAX_HOOK_INSTRUCTIONS_BYTES,
    MAX_HOOK_REASON_BYTES, MutationDispatchError, PostTurnEndHandler, PostTurnEndInput, PreToolUseAction,
    PreToolUseHandler, PreToolUseInput, PrepareRequestAction, PrepareRequestHandler, PrepareRequestInput, ScopeKind,
    SessionEndHandler, SessionEndInput, SessionStartHandler, SessionStartInput, StopAction, StopHandler, StopInput,
    TurnStartHandler, TurnStartInput,
};
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_host::trace_event;
use trogonai_harness_types::ToolCallId;

mod constants;
pub use constants::TRACE_SCOPE;

/// The handlers registered on each hook, before the runtime is closed.
///
/// [`freeze`](Self::freeze) takes `self`, so a late registration does not compile and the error
/// has nothing left to describe.
pub struct HookRuntime {
    tracer: Arc<Tracer>,
    pre_tool_use: Vec<Arc<dyn PreToolUseHandler>>,
    stop: Vec<Arc<dyn StopHandler>>,
    post_turn_end: Vec<Arc<dyn PostTurnEndHandler>>,
    attention_required: Vec<Arc<dyn AttentionRequiredHandler>>,
    turn_start: Vec<Arc<dyn TurnStartHandler>>,
    session_start: Vec<Arc<dyn SessionStartHandler>>,
    session_end: Vec<Arc<dyn SessionEndHandler>>,
    prepare_request: Vec<Arc<dyn PrepareRequestHandler>>,
}

impl HookRuntime {
    /// An empty runtime that records through `tracer`.
    #[must_use]
    pub fn new(tracer: Arc<Tracer>) -> Self {
        Self {
            tracer,
            pre_tool_use: Vec::new(),
            stop: Vec::new(),
            post_turn_end: Vec::new(),
            attention_required: Vec::new(),
            turn_start: Vec::new(),
            session_start: Vec::new(),
            session_end: Vec::new(),
            prepare_request: Vec::new(),
        }
    }

    /// Registers a handler that runs before a tool call.
    ///
    /// # Errors
    ///
    /// Returns [`DuplicateHandlerName`] when the hook already has a handler
    /// under that name.
    pub fn register_pre_tool_use(&mut self, handler: Arc<dyn PreToolUseHandler>) -> Result<(), DuplicateHandlerName> {
        register(&mut self.pre_tool_use, handler)
    }

    /// Registers a handler that runs when a turn is about to finish.
    ///
    /// # Errors
    ///
    /// Returns [`DuplicateHandlerName`] when the hook already has a handler
    /// under that name.
    pub fn register_stop(&mut self, handler: Arc<dyn StopHandler>) -> Result<(), DuplicateHandlerName> {
        register(&mut self.stop, handler)
    }

    /// Registers a handler for all lifecycle observer events as one operation.
    ///
    /// # Errors
    ///
    /// Returns [`DuplicateHandlerName`] without changing any registration if
    /// another handler has this name on any of the observer events.
    pub fn register_observer<H>(&mut self, handler: Arc<H>) -> Result<(), DuplicateHandlerName>
    where
        H: SessionStartHandler
            + TurnStartHandler
            + AttentionRequiredHandler
            + PostTurnEndHandler
            + SessionEndHandler
            + 'static,
    {
        let name = handler.name();
        ensure_available(&self.session_start, name)?;
        ensure_available(&self.turn_start, name)?;
        ensure_available(&self.attention_required, name)?;
        ensure_available(&self.post_turn_end, name)?;
        ensure_available(&self.session_end, name)?;

        self.session_start.push(handler.clone());
        self.turn_start.push(handler.clone());
        self.attention_required.push(handler.clone());
        self.post_turn_end.push(handler.clone());
        self.session_end.push(handler);
        Ok(())
    }

    /// Registers a handler that runs after a turn has finished.
    ///
    /// # Errors
    ///
    /// Returns [`DuplicateHandlerName`] when the hook already has a handler
    /// under that name.
    pub fn register_post_turn_end(&mut self, handler: Arc<dyn PostTurnEndHandler>) -> Result<(), DuplicateHandlerName> {
        register(&mut self.post_turn_end, handler)
    }

    /// Registers a handler that runs when the turn needs a person.
    ///
    /// # Errors
    ///
    /// Returns [`DuplicateHandlerName`] when the hook already has a handler
    /// under that name.
    pub fn register_attention_required(
        &mut self,
        handler: Arc<dyn AttentionRequiredHandler>,
    ) -> Result<(), DuplicateHandlerName> {
        register(&mut self.attention_required, handler)
    }

    /// Registers a handler that runs when a turn begins.
    ///
    /// # Errors
    ///
    /// Returns [`DuplicateHandlerName`] when the hook already has a handler
    /// under that name.
    pub fn register_turn_start(&mut self, handler: Arc<dyn TurnStartHandler>) -> Result<(), DuplicateHandlerName> {
        register(&mut self.turn_start, handler)
    }

    /// Registers a handler that runs when a session becomes the live one.
    ///
    /// # Errors
    ///
    /// Returns [`DuplicateHandlerName`] when the hook already has a handler
    /// under that name.
    pub fn register_session_start(
        &mut self,
        handler: Arc<dyn SessionStartHandler>,
    ) -> Result<(), DuplicateHandlerName> {
        register(&mut self.session_start, handler)
    }

    /// Registers a handler that runs before the live session stops being live.
    ///
    /// # Errors
    ///
    /// Returns [`DuplicateHandlerName`] when the hook already has a handler
    /// under that name.
    pub fn register_session_end(&mut self, handler: Arc<dyn SessionEndHandler>) -> Result<(), DuplicateHandlerName> {
        register(&mut self.session_end, handler)
    }

    /// Registers a handler that may rewrite a turn's instructions before it asks a model.
    ///
    /// # Errors
    ///
    /// Returns [`DuplicateHandlerName`] when the hook already has a handler
    /// under that name.
    pub fn register_prepare_request(
        &mut self,
        handler: Arc<dyn PrepareRequestHandler>,
    ) -> Result<(), DuplicateHandlerName> {
        register(&mut self.prepare_request, handler)
    }

    /// Closes the runtime and returns the view handlers are dispatched through.
    #[must_use]
    pub fn freeze(self) -> HookRuntimeView {
        HookRuntimeView {
            handlers: Arc::new(self),
        }
    }
}

fn ensure_available<H: Hook + ?Sized>(handlers: &[Arc<H>], name: &HandlerName) -> Result<(), DuplicateHandlerName> {
    if handlers.iter().any(|registered| registered.name() == name) {
        return Err(DuplicateHandlerName { name: name.clone() });
    }
    Ok(())
}

fn register<H: Hook + ?Sized>(handlers: &mut Vec<Arc<H>>, handler: Arc<H>) -> Result<(), DuplicateHandlerName> {
    ensure_available(handlers, handler.name())?;
    handlers.push(handler);
    Ok(())
}

/// A closed runtime, shared by everything that fires a hook.
#[derive(Clone)]
pub struct HookRuntimeView {
    handlers: Arc<HookRuntime>,
}

impl Default for HookRuntimeView {
    fn default() -> Self {
        Self::empty()
    }
}

impl HookRuntimeView {
    /// A view with no handlers, recording nothing.
    #[must_use]
    pub fn empty() -> Self {
        HookRuntime::new(Arc::new(Tracer::disabled())).freeze()
    }

    /// Whether any handler runs before a tool call.
    #[must_use]
    pub fn has_pre_tool_use(&self) -> bool {
        !self.handlers.pre_tool_use.is_empty()
    }

    /// Whether any handler runs when a turn is about to finish.
    #[must_use]
    pub fn has_stop(&self) -> bool {
        !self.handlers.stop.is_empty()
    }

    /// Whether any handler runs after a turn has finished.
    #[must_use]
    pub fn has_post_turn_end(&self) -> bool {
        !self.handlers.post_turn_end.is_empty()
    }

    /// Whether any handler runs when the turn needs a person.
    #[must_use]
    pub fn has_attention_required(&self) -> bool {
        !self.handlers.attention_required.is_empty()
    }

    /// Whether any handler runs when a turn begins.
    #[must_use]
    pub fn has_turn_start(&self) -> bool {
        !self.handlers.turn_start.is_empty()
    }

    /// Whether any handler runs when a session becomes the live one.
    #[must_use]
    pub fn has_session_start(&self) -> bool {
        !self.handlers.session_start.is_empty()
    }

    /// Whether any handler runs before the live session stops being live.
    #[must_use]
    pub fn has_session_end(&self) -> bool {
        !self.handlers.session_end.is_empty()
    }

    /// Whether any handler may rewrite a turn's instructions.
    #[must_use]
    pub fn has_prepare_request(&self) -> bool {
        !self.handlers.prepare_request.is_empty()
    }

    /// Runs the `PrepareRequest` chain and reports what the turn is sent instead, if anything.
    ///
    /// Each handler is shown what the handlers before it replaced. A handler that fails, is
    /// cancelled, or returns a piece over [`MAX_HOOK_INSTRUCTIONS_BYTES`] is recorded and skipped:
    /// the turn keeps the instructions it already had, so a broken hook never leaves it with none.
    /// Only a piece whose final text differs from the one the chain started with counts as
    /// replaced: a handler that returns the same prompt every turn, or a later one that restores
    /// what an earlier one changed, costs the turn no copy of its configuration.
    pub async fn run_prepare_request(&self, mut input: PrepareRequestInput) -> PrepareRequestAction {
        let mut shipped: Option<(String, String)> = None;
        for handler in &self.handlers.prepare_request {
            let trace = HandlerTrace::start(
                &self.handlers.tracer,
                HookKind::PrepareRequest,
                handler.name(),
                &input.invocation,
                None,
            );
            let action = match handler.run(input.clone()).await {
                Ok(action) => action,
                Err(error) => {
                    trace.fail(handler_error_name(&error));
                    continue;
                }
            };
            let PrepareRequestAction::Replace {
                system_prompt,
                turn_guidance,
            } = action
            else {
                trace.finish("unchanged");
                continue;
            };
            if [&system_prompt, &turn_guidance]
                .into_iter()
                .flatten()
                .any(|piece| piece.len() > MAX_HOOK_INSTRUCTIONS_BYTES)
            {
                trace.finish("replace_too_large");
                continue;
            }
            let changes = |current: &String, replacement: &Option<String>| {
                replacement.as_ref().is_some_and(|replacement| replacement != current)
            };
            if shipped.is_none()
                && (changes(&input.system_prompt, &system_prompt) || changes(&input.turn_guidance, &turn_guidance))
            {
                shipped = Some((input.system_prompt.clone(), input.turn_guidance.clone()));
            }
            if let Some(system_prompt) = system_prompt {
                input.system_prompt = system_prompt;
            }
            if let Some(turn_guidance) = turn_guidance {
                input.turn_guidance = turn_guidance;
            }
            trace.finish("replace");
        }

        let Some((shipped_prompt, shipped_guidance)) = shipped else {
            return PrepareRequestAction::Unchanged;
        };
        let prompt_replaced = input.system_prompt != shipped_prompt;
        let guidance_replaced = input.turn_guidance != shipped_guidance;
        if prompt_replaced || guidance_replaced {
            PrepareRequestAction::Replace {
                system_prompt: prompt_replaced.then_some(input.system_prompt),
                turn_guidance: guidance_replaced.then_some(input.turn_guidance),
            }
        } else {
            PrepareRequestAction::Unchanged
        }
    }

    /// Runs the `PreToolUse` chain and reports what the call became.
    ///
    /// Each handler is shown what the previous one rewrote, and the first block
    /// ends the chain.
    ///
    /// # Errors
    ///
    /// Returns [`MutationDispatchError`] when a handler fails, is cancelled, or
    /// answers with something the hook cannot use. The whole dispatch is
    /// abandoned: a hook that decides whether a tool runs has no safe partial
    /// answer.
    pub async fn run_pre_tool_use(&self, input: PreToolUseInput) -> Result<PreToolUseAction, MutationDispatchError> {
        if self.handlers.pre_tool_use.is_empty() {
            return Ok(PreToolUseAction::Unchanged);
        }

        let mut rewritten: Option<String> = None;
        for handler in &self.handlers.pre_tool_use {
            let trace = HandlerTrace::start(
                &self.handlers.tracer,
                HookKind::PreToolUse,
                handler.name(),
                &input.invocation,
                Some(&input.call_id),
            );

            let mut handler_input = input.clone();
            if let Some(arguments_json) = &rewritten {
                handler_input.arguments_json.clone_from(arguments_json);
            }

            let action = match handler.run(handler_input).await {
                Ok(action) => action,
                Err(error) => {
                    trace.fail(handler_error_name(&error));
                    return Err(MutationDispatchError::from_handler(handler.name().clone(), error));
                }
            };

            match action {
                PreToolUseAction::Unchanged => trace.finish("continue"),
                PreToolUseAction::Rewrite { arguments_json } => {
                    if arguments_json.len() > MAX_HOOK_ARGUMENTS_JSON_BYTES {
                        trace.finish("rewrite_too_large");
                        return Err(MutationDispatchError::HandlerOutputTooLarge {
                            name: handler.name().clone(),
                            bytes: arguments_json.len(),
                            limit: MAX_HOOK_ARGUMENTS_JSON_BYTES,
                        });
                    }
                    if !is_json_object(&arguments_json) {
                        trace.fail("InvalidHandlerOutput");
                        return Err(MutationDispatchError::InvalidHandlerOutput {
                            name: handler.name().clone(),
                        });
                    }
                    rewritten = Some(arguments_json);
                    trace.finish("rewrite");
                }
                PreToolUseAction::Block { reason } => {
                    if reason.is_empty() {
                        trace.finish("invalid_block");
                        return Err(MutationDispatchError::InvalidHandlerOutput {
                            name: handler.name().clone(),
                        });
                    }
                    if reason.len() > MAX_HOOK_REASON_BYTES {
                        trace.finish("block_too_large");
                        return Err(MutationDispatchError::HandlerOutputTooLarge {
                            name: handler.name().clone(),
                            bytes: reason.len(),
                            limit: MAX_HOOK_REASON_BYTES,
                        });
                    }
                    trace.finish("block");
                    return Ok(PreToolUseAction::Block { reason });
                }
            }
        }

        Ok(match rewritten {
            Some(arguments_json) => PreToolUseAction::Rewrite { arguments_json },
            None => PreToolUseAction::Unchanged,
        })
    }

    /// Runs the `Stop` chain and reports whether the turn finishes.
    ///
    /// The first continuation ends the chain.
    pub async fn run_stop(&self, input: StopInput) -> StopAction {
        for handler in &self.handlers.stop {
            let trace = HandlerTrace::start(
                &self.handlers.tracer,
                HookKind::Stop,
                handler.name(),
                &input.invocation,
                None,
            );

            let action = match handler.run(input.clone()).await {
                Ok(action) => action,
                Err(error) => {
                    trace.fail(handler_error_name(&error));
                    continue;
                }
            };

            match action {
                StopAction::Allow => trace.finish("allow"),
                StopAction::ContinueOnce { context } => {
                    if !input.can_continue {
                        trace.finish("continue_not_allowed");
                        return StopAction::Allow;
                    }
                    if context.len() > MAX_HOOK_CONTEXT_BYTES {
                        trace.finish("invalid_continue");
                        return StopAction::Allow;
                    }
                    trace.finish("continue_once");
                    return StopAction::ContinueOnce { context };
                }
            }
        }

        StopAction::Allow
    }

    /// Tells every `PostTurnEnd` handler the turn ended.
    ///
    /// A handler that fails is recorded and skipped: nothing here can change
    /// what already happened.
    pub async fn run_post_turn_end(&self, input: PostTurnEndInput) {
        for handler in &self.handlers.post_turn_end {
            let trace = HandlerTrace::start(
                &self.handlers.tracer,
                HookKind::PostTurnEnd,
                handler.name(),
                &input.invocation,
                None,
            );
            match handler.run(input.clone()).await {
                Ok(()) => trace.finish("ok"),
                Err(error) => trace.fail(handler_error_name(&error)),
            }
        }
    }

    /// Tells every `AttentionRequired` handler the turn needs a person.
    ///
    /// A handler that fails is recorded and skipped, as with
    /// [`run_post_turn_end`](Self::run_post_turn_end).
    pub async fn run_attention_required(&self, input: AttentionRequiredInput) {
        for handler in &self.handlers.attention_required {
            let trace = HandlerTrace::start(
                &self.handlers.tracer,
                HookKind::AttentionRequired,
                handler.name(),
                &input.invocation,
                None,
            );
            match handler.run(input.clone()).await {
                Ok(()) => trace.finish("ok"),
                Err(error) => trace.fail(handler_error_name(&error)),
            }
        }
    }

    /// Tells every `TurnStart` handler a turn has begun.
    ///
    /// A handler that fails is recorded and skipped, as with
    /// [`run_post_turn_end`](Self::run_post_turn_end).
    pub async fn run_turn_start(&self, input: TurnStartInput) {
        for handler in &self.handlers.turn_start {
            let trace = HandlerTrace::start(
                &self.handlers.tracer,
                HookKind::TurnStart,
                handler.name(),
                &input.invocation,
                None,
            );
            match handler.run(input.clone()).await {
                Ok(()) => trace.finish("ok"),
                Err(error) => trace.fail(handler_error_name(&error)),
            }
        }
    }

    /// Tells every `SessionStart` handler which session is live.
    ///
    /// A handler that fails is recorded and skipped, as with
    /// [`run_post_turn_end`](Self::run_post_turn_end).
    pub async fn run_session_start(&self, input: SessionStartInput) {
        for handler in &self.handlers.session_start {
            let trace = HandlerTrace::start(
                &self.handlers.tracer,
                HookKind::SessionStart,
                handler.name(),
                &input.invocation,
                None,
            );
            match handler.run(input.clone()).await {
                Ok(()) => trace.finish("ok"),
                Err(error) => trace.fail(handler_error_name(&error)),
            }
        }
    }

    /// Tells every `SessionEnd` handler the live session is ending.
    ///
    /// A handler that fails is recorded and skipped, as with
    /// [`run_post_turn_end`](Self::run_post_turn_end).
    pub async fn run_session_end(&self, input: SessionEndInput) {
        for handler in &self.handlers.session_end {
            let trace = HandlerTrace::start(
                &self.handlers.tracer,
                HookKind::SessionEnd,
                handler.name(),
                &input.invocation,
                None,
            );
            match handler.run(input.clone()).await {
                Ok(()) => trace.finish("ok"),
                Err(error) => trace.fail(handler_error_name(&error)),
            }
        }
    }
}

const fn handler_error_name(error: &HandlerError) -> &'static str {
    match error {
        HandlerError::Failed { .. } => "Failed",
        HandlerError::Cancelled => "Cancelled",
    }
}

fn is_json_object(candidate: &str) -> bool {
    serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(candidate).is_ok()
}

fn trace_context(invocation: &Invocation) -> TraceContext {
    let mut context = TraceContext::new();
    if let Some(turn) = invocation.turn.and_then(|turn| turn.get().try_into().ok()) {
        context = context.with_turn(turn);
    }
    if let Some(subagent) = invocation.scope.ordinal().and_then(|subagent| subagent.try_into().ok()) {
        context = context.with_subagent(subagent);
    }
    context
}

struct HandlerTrace<'a> {
    tracer: &'a Tracer,
    kind: HookKind,
    handler: &'a HandlerName,
    scope: ScopeKind,
    context: TraceContext,
    call_id: Option<&'a ToolCallId>,
    started: Duration,
}

impl<'a> HandlerTrace<'a> {
    fn start(
        tracer: &'a Tracer,
        kind: HookKind,
        handler: &'a HandlerName,
        invocation: &'a Invocation,
        call_id: Option<&'a ToolCallId>,
    ) -> Self {
        let trace = Self {
            tracer,
            kind,
            handler,
            scope: invocation.scope.kind(),
            context: trace_context(invocation),
            call_id,
            started: tracer.clock().elapsed(),
        };
        trace.emit("handler_start", format_args!(""));
        trace
    }

    fn finish(&self, outcome: &str) {
        let duration_ms = self.duration_ms();
        self.emit(
            "handler_finish",
            format_args!(" duration_ms={duration_ms} outcome={outcome}"),
        );
    }

    fn fail(&self, error: &str) {
        let duration_ms = self.duration_ms();
        self.emit(
            "handler_finish",
            format_args!(" duration_ms={duration_ms} outcome=error error={error}"),
        );
    }

    fn duration_ms(&self) -> u128 {
        self.tracer.clock().elapsed().saturating_sub(self.started).as_millis()
    }

    fn emit(&self, event: &str, tail: std::fmt::Arguments<'_>) {
        let lifecycle_event = self.kind.lifecycle_event();
        let handler = self.handler.as_str();
        let scope = self.scope.label();
        match self.call_id {
            Some(call_id) => trace_event!(
                self.tracer,
                TRACE_SCOPE,
                event,
                self.context,
                "lifecycle_event={lifecycle_event} handler={handler} scope={scope} call_id={call_id}{tail}"
            ),
            None => trace_event!(
                self.tracer,
                TRACE_SCOPE,
                event,
                self.context,
                "lifecycle_event={lifecycle_event} handler={handler} scope={scope}{tail}"
            ),
        }
    }
}

#[cfg(test)]
mod tests;
