//! Asking the client whether a tool call may run.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_permissions::{
    PermissionRequest, PromptAnswer, PromptFailed, PromptResponse, Prompter, SessionGrant,
};
use trogonai_harness_session::{AWAITING_APPROVAL_TOOL_OUTPUT, INTERRUPTED_TOOL_OUTPUT};
use trogonai_harness_text::FileReview;
use trogonai_harness_types::{ToolCall, ToolCallId};

use crate::hooks::{PermissionEvaluation, Wait, WaitOutcome};
use crate::jsonrpc::RequestId;
use crate::outbound::PermissionReply;
use crate::prompt::context::AcpContext;
use crate::prompt::recovery_checkpoint::{CheckpointWriteError, reanswer_kept_call};
use crate::prompt::tool_arguments::{InvalidToolArgumentsJsonError, write_validated_tool_arguments};
use crate::prompt::tool_kind::map_tool_kind;
use crate::wire::{self, PermissionPrompt};

mod constants;
use constants::REQUEST_PERMISSION;

/// Asks the connected client, and remembers what it said for the session.
pub struct AcpPrompter<Transport> {
    /// The turn this asks on behalf of.
    turn: Rc<RefCell<AcpContext<Transport>>>,
}

impl<Transport> AcpPrompter<Transport> {
    /// A prompter that asks on `turn`'s connection.
    #[must_use]
    pub const fn new(turn: Rc<RefCell<AcpContext<Transport>>>) -> Self {
        Self { turn }
    }

    pub(super) fn hosted_tool_restriction(&self, call: &ToolCall) -> Option<&'static str> {
        let turn = self.turn.borrow();
        let connection = turn.handles().connection.borrow();
        let hosted = connection.hosted.as_ref()?;
        if let Some(reason) = hosted.tool_restriction(&call.name) {
            return Some(reason);
        }
        if let Some(state) = &hosted.tool_state {
            // TurnCallIds renames reused provider IDs for the journal. A rename grants no new dispatch.
            if call.wire_id() != &call.id {
                state.deny(&call.id);
            }
            if !state.eligible(&call.id) {
                return Some("The call ID is not eligible for dispatch.");
            }
        }
        None
    }

    /// Starts reporting the evaluation of `call`'s permission, when a host
    /// opted in to hooks.
    pub(crate) fn permission_evaluation(&self, call: &ToolCall) -> Option<PermissionEvaluation> {
        let turn = self.turn.borrow();
        let hooks = turn.handles().hooks.as_ref()?;
        Some(hooks.permission_evaluation(turn.session_id().clone(), turn.turn_id(), &call.id, call.name.as_str()))
    }

    /// Closes the card a question about a program's call opened.
    ///
    /// The program's call is not a turn call, so nothing else would ever
    /// finish its card: it would stay pending until the turn ended and then
    /// be swept as failed. The card shows the question's answer; what the call
    /// itself returned is reported inside the program's own result.
    pub(crate) fn close_nested_question(&self, call: &ToolCall, admitted: bool) {
        let turn = self.turn.borrow();
        if !turn.tool_call_card_open(&call.id) {
            return;
        }
        let sent = if admitted {
            turn.send_tool_call_completed_with_command_result(
                &call.id,
                Some("Approved; the call runs inside the program."),
                None,
            )
        } else {
            turn.send_tool_call_error(&call.id, "Not approved; the program was told.")
        };
        if let Err(error) = sent {
            trogonai_harness_host::trace_log!(
                turn.handles().host.tracer,
                "acp",
                "nested question card left open call_id={} err={error}",
                call.id
            );
        }
    }

    /// Changes what the session's kept checkpoint says about `call` from
    /// `from` to `to`, when it says `from`.
    async fn reanswer_kept(&self, call: &ToolCallId, from: &str, to: &str) -> Result<(), CheckpointWriteError> {
        let (session, host) = {
            let turn = self.turn.borrow();
            (turn.handles().session.clone(), Rc::clone(&turn.handles().host))
        };
        reanswer_kept_call(&session, &host, call, from, to).await
    }

    fn approval_wait(&self, request_id: u64, call_id: &trogonai_harness_types::ToolCallId) -> Option<Wait> {
        let turn = self.turn.borrow();
        let hooks = turn.handles().hooks.as_ref()?;
        Some(hooks.approval_wait(turn.session_id().clone(), turn.turn_id(), call_id, request_id))
    }

    /// Announces the call and sends the question, without waiting for it.
    ///
    /// Split from the wait so that every borrow of the turn ends before the
    /// answer is awaited, and so the failure path has one place to unwind.
    fn ask(&self, request_id: u64, request: &PermissionRequest, call: &ToolCall) -> Result<(), PromptFailed> {
        let mut turn = self.turn.borrow_mut();
        let tool_call_id = turn
            .send_tool_call_pending(call)
            .map_err(|failure| PromptFailed::Broken(failure.to_string()))?;
        let validated_arguments =
            write_validated_tool_arguments(&call.arguments_json).map_err(|InvalidToolArgumentsJsonError| {
                PromptFailed::Broken("tool arguments are not valid json".into())
            })?;
        let repository_git_programs = request.repository_git_programs_text();
        let hosted = turn.handles().connection.borrow().hosted.is_some();
        let prompt = PermissionPrompt {
            session_id: turn.session_id(),
            tool_call_id: &tool_call_id,
            title: if hosted { call.name.as_str() } else { request.label() },
            kind: map_tool_kind(&call.name),
            raw_input_json: &validated_arguments,
            content_text: repository_git_programs.as_deref(),
            parent_tool_call_id: turn.delegating_call(),
        };
        let version = turn.handles().connection.borrow().protocol_version;
        let mut params: serde_json::Value = serde_json::from_str(&wire::permission_request_params(version, &prompt))
            .map_err(|failure| PromptFailed::Broken(failure.to_string()))?;
        if hosted {
            params["options"]
                .as_array_mut()
                .ok_or(PromptFailed::Unavailable)?
                .retain(|option| option["kind"] != "allow_always");
        }
        let id = i64::try_from(request_id)
            .map_err(|_| PromptFailed::Broken("the request id does not fit a json number".into()))?;
        turn.observe(
            trogonai_harness_output::session_event::SessionEvent::PermissionRequested {
                request_id: trogonai_harness_output::session_event::PermissionRequestId::new(request_id),
                call_id: call.id.clone(),
                tool_name: call.name.clone(),
                arguments_json: call.arguments_json.clone(),
                command: request.command().map(str::to_owned),
                repository_git_programs: request.repository_git_programs().to_vec(),
                repository_git_programs_incomplete: request.repository_git_programs_incomplete(),
            },
        );
        turn.handles()
            .writer
            .lock()
            .write_request(&RequestId::Integer(id), REQUEST_PERMISSION, &params)
            .map_err(PromptFailed::Broken)
    }
}

#[async_trait(?Send)]
impl<Transport> Prompter for AcpPrompter<Transport> {
    /// Shows the call as pending, asks about it, and waits for the answer.
    ///
    /// The diff and the grants a wider answer would write are not passed on:
    /// ACP's `session/request_permission` carries neither, and the client
    /// draws the change from the tool call it was already shown.
    ///
    /// A client already holding a question cannot be shown a second one, so
    /// no id is reserved and the call is refused for want of a permission
    /// rather than for anything anyone said.
    async fn request(
        &self,
        request: PermissionRequest,
        call: &ToolCall,
        _review: Option<&FileReview<'_>>,
        _grant_offer: &[SessionGrant],
    ) -> Result<PromptResponse, PromptFailed> {
        let outbound = Arc::clone(&self.turn.borrow().handles().outbound);
        let request_id = outbound.begin_permission_request().ok_or(PromptFailed::Unavailable)?;

        // Kept as best effort: a session that stops before it is written says
        // the call may have executed, which is what it said before.
        let _ = self
            .reanswer_kept(&call.id, INTERRUPTED_TOOL_OUTPUT, AWAITING_APPROVAL_TOOL_OUTPUT)
            .await;
        if let Err(failure) = self.ask(request_id, &request, call) {
            outbound.cancel_permission_request(request_id);
            let _ = outbound.await_permission_decision(request_id).await;
            return Err(failure);
        }

        let (lifecycle, writer) = {
            let turn = self.turn.borrow();
            (turn.handles().lifecycle.clone(), turn.handles().writer.clone())
        };
        lifecycle.begin_person_wait(&writer);
        let wait = self.approval_wait(request_id, &call.id);
        let reply = outbound.await_permission_reply(request_id).await;
        let resumes = !self.turn.borrow().handles().session.cancel_token.is_cancelled();
        lifecycle.end_person_wait(&writer, resumes);
        if let Some(wait) = wait {
            wait.end(match reply {
                PermissionReply::Answered(PromptAnswer::Deny) => WaitOutcome::Denied,
                PermissionReply::Answered(_) => WaitOutcome::Accepted,
                PermissionReply::Cancelled => WaitOutcome::Cancelled,
                PermissionReply::Failed => WaitOutcome::Failed,
            });
        }
        let hosted = self.turn.borrow().handles().connection.borrow().hosted.clone();
        let answer = match reply.answer() {
            PromptAnswer::Always if hosted.is_some() => PromptAnswer::Deny,
            answer => answer,
        };
        if answer == PromptAnswer::Deny
            && let Some(state) = hosted.as_ref().and_then(|turn| turn.tool_state.as_ref())
        {
            state.deny(&call.id);
        }
        if answer != PromptAnswer::Deny {
            // The call runs next. A session that stops while it runs must not
            // say it never ran, so an allowed call that cannot be written down
            // as running is not run.
            self.reanswer_kept(&call.id, AWAITING_APPROVAL_TOOL_OUTPUT, INTERRUPTED_TOOL_OUTPUT)
                .await
                .map_err(|failure| PromptFailed::Broken(failure.to_string()))?;
        }
        if let Some(hosted) = hosted
            && answer == PromptAnswer::Once
        {
            let mut permits = hosted.approvals.lock().map_err(|_| PromptFailed::Unavailable)?;
            if permits.insert(call.id.clone(), call.clone()).is_some() {
                return Err(PromptFailed::Unavailable);
            }
        }
        Ok(PromptResponse::new(answer, None))
    }

    /// Keeps an "allow for this session" answer on the session itself.
    async fn retain_grant(&self, grant: &SessionGrant) -> Result<bool, PromptFailed> {
        self.turn
            .borrow()
            .handles()
            .session
            .settings_mut()
            .session_grants
            .allow(grant.clone());
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
