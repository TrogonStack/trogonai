//! Running one tool call over ACP, and reporting how it went.
//!
//! `executeToolCall` also copies `request.root_user_intent_context`,
//! `request.root_user_messages`, `request.root_user_evidence_complete`,
//! `request.session_grants`, `request.advertised_dynamic_tool_names` and
//! `request.max_tool_result_bytes` onto the wide `tool_runtime.Context` it
//! builds, and wires an elicitation responder plus web-search and web-fetch
//! progress contexts onto it too. [`crate::prompt::tool_machine::ToolContext`]'s
//! port carries none of that, its own module doc already names the gap,
//! and [`trogonai_harness_agent::tool_runtime::execute_authorized`] takes the request
//! directly rather than a context assembled from it, so there is nothing
//! left here to copy onto anything. That wiring stays deferred to whichever
//! slice closes `tool_machine.rs`'s own gap, exactly as its doc says.

use std::sync::Arc;

use trogonai_harness_agent::parallel_execution::ToolRunError;
use trogonai_harness_agent::subagent_adapter::tool_execution_failure_body;
use trogonai_harness_agent::tool_contracts::{ToolExecutionRequest, ToolExecutionResult, ToolExecutionStatus};
use trogonai_harness_agent::tool_presentation::LifecycleDeliveryFailedError;
use trogonai_harness_agent::tool_runtime::{ToolMachine, execute_authorized};
use trogonai_harness_host::Clock;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_mcp::runtime::{Access, DynamicToolCaller};
use trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT;
use trogonai_harness_tooling::is_provider_search_alias;
use trogonai_harness_types::{ToolCall, ToolCallId, ToolLifecycleEvent, ToolLifecycleId, ToolName};

use crate::prompt::context::{AcpContext, SendError, unannounced_tool_call_id};
use crate::prompt::mcp_bridge::{active_mcp, mcp_has_tool};
use crate::prompt::tool_machine::ToolMachineParts;
use crate::prompt::tool_update::tool_update_content_text;
use crate::tool_call_presentation::{running_shell_session, shell_update_content_text};

/// Everything [`execute_authorized`] needs, resolved from the turn
/// synchronously, plus what the completion step needs once it returns.
///
/// Split out of what was once a single `execute_tool_call` so that a caller
/// holding the turn behind a borrowed guard (`SharedTurn::execute`, in
/// `handle_prompt.rs`) can drop that guard for the one `.await` in between:
/// [`begin_tool_call_execution`] resolves this synchronously and releases
/// the guard, the caller awaits [`execute_authorized`] against
/// [`Self::machine`] with no guard held at all, and
/// [`finish_tool_call_execution`] re-takes the guard only for the
/// synchronous completion call. `parts` and `clock` are kept apart (rather
/// than collapsed into an owned `ToolMachine`) because [`ToolMachine`]
/// borrows both.
pub struct ToolCallExecutionPrelude {
    call: ToolCall,
    acp_id: ToolCallId,
    parts: ToolMachineParts,
    clock: Arc<dyn Clock>,
    tracer: Arc<Tracer>,
    entropy: Arc<dyn trogonai_harness_host::Entropy>,
}

impl ToolCallExecutionPrelude {
    /// The machine [`execute_authorized`] runs the call against.
    #[must_use]
    pub fn machine(&self) -> ToolMachine<'_> {
        self.parts.machine(self.clock.as_ref())
    }

    /// Runs the retained authority through its canonical native commit environment.
    ///
    /// Host-executed tools retain their own host preflight and publication path.
    ///
    /// # Errors
    /// Returns the same failures as [`execute_authorized`].
    pub async fn execute(&self, request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        let context = self.parts.context();
        let mutations =
            context.host.directories().map(
                |directories| trogonai_harness_agent::tool_runtime::FileMutationMachine {
                    environment: trogonai_harness_tooling::mutation_commit::ApplyEnvironment {
                        directories,
                        entropy: self.entropy.as_ref(),
                        clock: self.clock.as_ref(),
                        cancel: &context.cancel,
                    },
                    tracer: self.tracer.as_ref(),
                },
            );
        let mut machine = self.machine();
        machine.mutations = mutations.as_ref();
        machine.approver = request.approver;
        execute_authorized(&machine, request).await
    }

    /// The call this prelude runs.
    #[must_use]
    pub const fn call(&self) -> &ToolCall {
        &self.call
    }

    /// The same prelude, with `caller` as the session's live MCP dispatch.
    #[must_use]
    pub fn with_dynamic_tools(mut self, caller: Arc<dyn DynamicToolCaller>) -> Self {
        self.parts = self.parts.with_dynamic_tools(caller);
        self
    }
}

/// Announces the call as pending and resolves what running it needs, all
/// synchronously so a caller's borrow of `ctx` need not outlive this call.
#[must_use]
pub fn begin_tool_call_execution<Transport>(
    ctx: &mut AcpContext<Transport>,
    request: &ToolExecutionRequest<'_>,
) -> ToolCallExecutionPrelude {
    let call = request.call.clone();

    let acp_id = ctx
        .send_tool_call_pending(&call)
        .unwrap_or_else(|_| unannounced_tool_call_id());
    let _ = ctx.send_tool_call_progress_text(&acp_id, None);

    let parts = ctx.admitted_tool_machine(request);
    let clock = Arc::clone(&ctx.handles().host.clock);
    let tracer = Arc::clone(&ctx.handles().host.tracer);
    let entropy = Arc::clone(&ctx.handles().host.entropy);

    ToolCallExecutionPrelude {
        call,
        acp_id,
        parts,
        clock,
        tracer,
        entropy,
    }
}

/// Reports how the call [`begin_tool_call_execution`] started went.
///
/// # Errors
///
/// Returns [`ToolRunError`] when the call produced no result at all, as
/// opposed to producing a result that says it failed.
pub fn finish_tool_call_execution<Transport>(
    ctx: &mut AcpContext<Transport>,
    prelude: ToolCallExecutionPrelude,
    outcome: Result<ToolExecutionResult, ToolRunError>,
) -> Result<ToolExecutionResult, ToolRunError> {
    match outcome {
        Ok(result) => Ok(complete_authorized_tool_call_transport(
            ctx,
            &prelude.call,
            &prelude.acp_id,
            result,
            &prelude.tracer,
        )),
        Err(ToolRunError::Cancelled) => {
            send_tool_call_unknown(ctx, &prelude.acp_id, None, None);
            Err(ToolRunError::Cancelled)
        }
        Err(error) => {
            let error_text = format_tool_execution_error(&prelude.call.name, &error);
            send_authorized_tool_call_error(ctx, &prelude.acp_id, &error_text);
            Err(error)
        }
    }
}

/// Runs one call and reports it over the connection as it goes.
///
/// Announces the call as pending, marks it running, runs it, and reports the outcome. Kept for
/// callers that hold `ctx` as a plain `&mut` rather than behind a borrowed guard (there is
/// nothing to split a lock-release around): [`SharedTurn::execute`] in `handle_prompt.rs`, the
/// one caller that does hold a guard, calls [`begin_tool_call_execution`],
/// [`execute_authorized`] and [`finish_tool_call_execution`] directly instead, so its guard is
/// not held across the `.await` between them.
///
/// # Errors
///
/// Returns [`ToolRunError`] when the call produced no result at all, as
/// opposed to producing a result that says it failed.
pub async fn execute_tool_call<Transport>(
    ctx: &mut AcpContext<Transport>,
    request: ToolExecutionRequest<'_>,
) -> Result<ToolExecutionResult, ToolRunError> {
    let log = ctx.handles().session.log.clone();
    let mut result_writer = {
        let mut writable = log.lock().await;
        writable
            .as_mut()
            .and_then(|session| session.child_capability().ok())
            .and_then(|capability| capability.tool_results_writer().ok())
    };
    let limit = trogonai_harness_tooling::OutputLimit {
        max_bytes: request.max_tool_result_bytes,
    };
    ctx.handles()
        .session
        .journal
        .before_effect(&request.call)
        .await
        .map_err(|error| ToolRunError::Failed(format!("portable journal: {error}")))?;
    let prelude = begin_tool_call_execution(ctx, &request);
    let mut outcome = ctx.handles().session.journal.run_effect(prelude.execute(request)).await;
    if let Ok(result) = &mut outcome {
        let inline = ctx.handles().cfg.inline_tool_results;
        trogonai_harness_agent::runtime_execution_memory::retain_tool_text_with_display(
            result_writer.as_mut(),
            &prelude.call,
            result,
            limit,
            inline,
        )
        .await;
    }
    ctx.handles()
        .session
        .journal
        .record_result(&prelude.call, &outcome)
        .await;
    finish_tool_call_execution(ctx, prelude, outcome)
}

/// Reports a call's failure over the connection.
///
/// Sandbox-widening retry suppression is retired with OS sandboxing: every authorized error is
/// reported.
fn send_authorized_tool_call_error<Transport>(ctx: &AcpContext<Transport>, acp_id: &ToolCallId, error_text: &str) {
    let _ = ctx.send_tool_call_error(acp_id, error_text);
}

/// Reports a call that was stopped after it was dispatched.
///
/// It may already have taken effect, so it ends `Unknown` and observers are
/// given the words the journal and the next request use for it. The client's
/// card shows what a command printed, when it printed anything.
pub(super) fn send_tool_call_unknown<Transport>(
    ctx: &AcpContext<Transport>,
    acp_id: &ToolCallId,
    printed: Option<&str>,
    command_result_json: Option<&str>,
) {
    ctx.retain_tool_result(acp_id, INTERRUPTED_TOOL_OUTPUT);
    let _ = ctx.send_tool_call_error_with_outcome(
        acp_id,
        printed.unwrap_or(INTERRUPTED_TOOL_OUTPUT),
        command_result_json,
        trogonai_harness_types::ToolOutcomeKind::Unknown,
    );
}

/// Completes the transport for a call that ran.
///
/// Awaiting sandbox widening is retired; every result completes immediately.
fn complete_authorized_tool_call_transport<Transport>(
    ctx: &AcpContext<Transport>,
    call: &ToolCall,
    acp_id: &ToolCallId,
    result: ToolExecutionResult,
    tracer: &Tracer,
) -> ToolExecutionResult {
    complete_tool_call_transport(ctx, call, acp_id, result, tracer)
}

/// Sends what a finished call's transport still owes the client: an error, a
/// deferred completion for a committed file change, or an ordinary
/// completion.
///
/// `output_text` is read out of `result` once, before anything below mutates it, because
/// [`tool_update_content_text`] borrows from the result it is given and the deferred-completion
/// branch needs to write into that same result afterward. A finished shell call shows what the
/// command printed rather than its result JSON.
fn complete_tool_call_transport<Transport>(
    ctx: &AcpContext<Transport>,
    call: &ToolCall,
    acp_id: &ToolCallId,
    mut result: ToolExecutionResult,
    tracer: &Tracer,
) -> ToolExecutionResult {
    if result.cancelled {
        let printed = shell_update_content_text(call.name.as_str(), &result.model_output, tracer)
            .or_else(|| (!result.script_changes.is_empty()).then(|| result.model_output.clone()));
        send_tool_call_unknown(ctx, acp_id, printed.as_deref(), result.command_result_json.as_deref());
        return result;
    }
    let preview = tool_update_content_text(&result, tracer);
    let output_text = shell_update_content_text(call.name.as_str(), &result.model_output, tracer)
        .unwrap_or_else(|| preview.to_owned());
    ctx.retain_tool_result(acp_id, &result.model_output);

    if let Some(session) = running_shell_session(call.name.as_str(), &result.model_output) {
        let _ = ctx.hold_running_shell_card(acp_id, session, &output_text);
        return result;
    }
    if let Some(session) = shell_session_argument(call)
        && crate::tool_call_presentation::shell_run_ended(call.name.as_str(), &result.model_output)
    {
        ctx.release_running_shell_cards(&session, result.status == ToolExecutionStatus::Failure, &output_text);
    }

    if result.status == ToolExecutionStatus::Failure {
        // A call the host or tool refused after it was admitted, such as a
        // file change the host would not commit, ends Denied, as the durable
        // record and the native row already say; anything else failed.
        let outcome = if result.was_denied() {
            trogonai_harness_types::ToolOutcomeKind::Denied
        } else {
            trogonai_harness_types::ToolOutcomeKind::Failed
        };
        let _ =
            ctx.send_tool_call_error_with_outcome(acp_id, &output_text, result.command_result_json.as_deref(), outcome);
        return result;
    }

    // Only a committed change to a file hands one off, and only a tool that
    // declares the change commits it, so the handoff is what marks it.
    if result.committed_file_handoff.is_some() {
        let command_result_json = result.command_result_json.clone();
        result.deferred_tool_completion = Some(trogonai_harness_agent::tool_contracts::DeferredToolCompletion {
            transport_id: acp_id.as_str().to_owned(),
            content_text: output_text,
            command_result_json,
        });
        return result;
    }

    let _ = ctx.send_tool_call_completed_with_command_result(
        acp_id,
        Some(&output_text),
        result.command_result_json.as_deref(),
    );
    result
}

/// The session a `shell` call observed or stopped, as its arguments name it.
fn shell_session_argument(call: &ToolCall) -> Option<String> {
    if !trogonai_harness_types::command_tool::is_shell_tool(call.name.as_str()) {
        return None;
    }
    let arguments: serde_json::Value = serde_json::from_str(&call.arguments_json).ok()?;
    trogonai_harness_tools::shell::try_decode(&arguments).ok()?.session_id
}

/// What the model is told about a call that produced no result at all.
#[must_use]
pub fn format_tool_execution_error(tool_name: &ToolName, error: &ToolRunError) -> String {
    tool_execution_failure_body(tool_name, error)
}

/// Announces a call the turn just started running, and says nothing about
/// any other lifecycle event.
///
/// # Errors
///
/// Returns [`LifecycleDeliveryFailedError`] when the call could not be announced.
pub fn push_tool_lifecycle<Transport>(
    ctx: &mut AcpContext<Transport>,
    event: ToolLifecycleEvent,
) -> Result<(), LifecycleDeliveryFailedError> {
    match event {
        ToolLifecycleEvent::Provisional(provisional) => {
            let Some(tool_name) = provisional.tool_name.as_ref() else {
                return Ok(());
            };
            if !is_provider_search_alias(tool_name.as_str()) {
                return Ok(());
            }
            let call =
                ToolCall::provider_executed(provisional.id.call, tool_name.clone(), "{}".to_owned(), String::new());
            ctx.send_tool_call_pending(&call)
                .map(|_| ())
                .map_err(|_| LifecycleDeliveryFailedError)
        }
        ToolLifecycleEvent::AuthoritativeStarted(started) => {
            let mut call = ToolCall::local(
                started.id.call,
                started.tool_name,
                started.arguments_json.unwrap_or_else(|| "{}".to_owned()),
            );
            call.resolved_display_target = started.resolved_display_target;
            ctx.send_tool_call_pending(&call)
                .map(|_| ())
                .map_err(|_| LifecycleDeliveryFailedError)
        }
        ToolLifecycleEvent::Terminal(terminal) => ctx
            .send_provider_terminal(&terminal.id.call, &terminal.outcome)
            .map_err(|_| LifecycleDeliveryFailedError),
        ToolLifecycleEvent::Progress { .. } | ToolLifecycleEvent::TurnFinished(_) => Ok(()),
    }
}

/// Reports one chunk of a running command's output against the call it
/// belongs to.
///
/// # Errors
///
/// Returns [`SendError`] when the frame does not reach the client.
pub fn on_command_output_chunk<Transport>(
    ctx: &AcpContext<Transport>,
    lifecycle_id: Option<&ToolLifecycleId>,
    chunk: &str,
) -> Result<(), SendError> {
    let Some(id) = lifecycle_id else {
        return Ok(());
    };
    ctx.send_tool_call_progress_text(&id.call, Some(chunk))
}

/// The synchronous half of [`lifecycle_dynamic_mcp_tool_available`]: whether
/// `name` is even a candidate, and if so, the session's own MCP handle to
/// resolve that candidate against.
///
/// Split out so a caller holding `ctx` through a borrowed guard (a
/// `SharedTurn`'s `Ref`, say) can call this inside that borrow's own
/// synchronous scope, drop the guard, and only then await
/// [`mcp_has_tool`] against the returned handle. `ctx: &AcpContext` as a
/// parameter of an `async fn` would instead force the guard to stay borrowed
/// for the whole awaited call, regardless of how little of the body actually
/// runs after the first suspension.
#[must_use]
pub fn dynamic_mcp_tool_admission<Transport>(
    ctx: &AcpContext<Transport>,
    name: &ToolName,
    advertised_dynamic_tool_names: &[ToolName],
) -> Option<crate::session_mcp::SessionMcp> {
    ctx.tool_registry()
        .names_dynamic_mcp_tool(name, advertised_dynamic_tool_names)
        .then(|| active_mcp(ctx))
}

/// Whether `name` is a dynamic MCP tool this turn's session can still confirm.
///
/// Per the established pattern for this exact guard shape (target-split by seam value, not
/// `cfg`), the guard is dropped rather than translated.
///
/// Built on [`dynamic_mcp_tool_admission`] rather than on
/// `dynamic_mcp_tool_available` directly: this caller's only admission
/// source is the turn's own MCP handle, so there is nothing left for a
/// `dyn DynamicToolAdmission` indirection to add once that handle is
/// resolved up front.
pub async fn lifecycle_dynamic_mcp_tool_available<Transport>(
    ctx: &AcpContext<Transport>,
    name: &ToolName,
    advertised_dynamic_tool_names: &[ToolName],
) -> bool {
    let Some(mcp) = dynamic_mcp_tool_admission(ctx, name, advertised_dynamic_tool_names) else {
        return false;
    };
    mcp_has_tool(&mcp, name.as_str(), Access::Unrestricted).await
}

#[cfg(test)]
mod tests;
