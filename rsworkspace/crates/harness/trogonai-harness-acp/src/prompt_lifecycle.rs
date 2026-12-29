//! How a turn is followed on a revision that answers `session/prompt` when
//! its message is accepted.
//!
//! Version 1 holds the prompt open and answers it with the stop reason once
//! the turn ends. Version 2 answers with the accepted message's id as soon
//! as the message joins the conversation, echoes that message back under the
//! same id, and reports the rest as `state_update`s: `running` while the turn
//! works, `requires_action` while it waits on the person, and `idle` with the
//! stop reason, or with the error, once it ends. A failure after acceptance
//! is that idle state, never an error response.
//!
//! [`PromptLifecycle`] is what the turn and the slot answering its request
//! share to keep that straight: whether the prompt was accepted, under which
//! id, and how many waits on the person are open. Every method does nothing
//! on a version 1 connection, so version 1 output is untouched.

use std::cell::RefCell;
use std::rc::Rc;

use trogonai_harness_types::TurnOperation;

use crate::execution_policy::{MAX_RETAINED_OPERATIONS, store_answer};

use crate::jsonrpc::{RequestId, RpcError, error_code};
use crate::prompt_seam::{PromptHandles, TerminalOutcome};
use crate::server::SharedWriter;
use crate::wire::v2::TurnState;
use crate::wire::{self, ProtocolVersion, StopReason, Update, generate_message_id, v2};

/// What a turn and the slot answering its request share about how far the
/// prompt has got. Clones share one state.
#[derive(Debug, Clone, Default)]
pub struct PromptLifecycle(Rc<RefCell<LifecycleState>>);

#[derive(Debug, Default)]
struct LifecycleState {
    /// Set once the prompt was accepted: the session it joined and the id
    /// its message goes by.
    accepted: Option<Accepted>,
    /// How many questions to the person are waiting for an answer.
    person_waits: u32,
    /// The operation this prompt names.
    operation: Option<TurnOperation>,
}

#[derive(Debug, Clone)]
struct Accepted {
    session_id: String,
    message_id: String,
}

impl PromptLifecycle {
    /// The id the accepted message goes by, once a version 2 prompt was
    /// accepted.
    #[must_use]
    pub fn accepted_message_id(&self) -> Option<String> {
        self.0
            .borrow()
            .accepted
            .as_ref()
            .map(|accepted| accepted.message_id.clone())
    }

    pub(crate) fn foreground_state(&self) -> Option<v2::ForegroundState> {
        let state = self.0.borrow();
        state.accepted.as_ref()?;
        Some(if state.person_waits > 0 {
            v2::ForegroundState::RequiresAction
        } else {
            v2::ForegroundState::Running
        })
    }

    /// Names the operation this prompt is, for the turn to keep.
    pub(crate) fn name(&self, operation: TurnOperation) {
        self.0.borrow_mut().operation = Some(operation);
    }

    /// Whether `operations` holds the one this prompt names.
    pub(crate) fn is_named_in(&self, operations: &[TurnOperation]) -> bool {
        self.0
            .borrow()
            .operation
            .as_ref()
            .is_some_and(|own| operations.iter().any(|operation| operation.id == own.id))
    }

    /// Adds the operation this prompt names to the ones its turn already
    /// answers, each with the response a retry of it is given. Until the turn
    /// `ended` only an accepted version 2 prompt has one.
    pub(crate) fn keep_operations(
        &self,
        operations: &mut Vec<TurnOperation>,
        version: ProtocolVersion,
        ended: Option<&TerminalOutcome>,
    ) {
        if let Some(mut own) = self.0.borrow().operation.clone() {
            own.answer = match ended {
                Some(outcome) => Some(store_answer(self.answer(version, outcome).replayable())),
                None => self.accepted_message_id().map(|id| v2::prompt_response(&id)),
            };
            operations.retain(|operation| operation.id != own.id);
            operations.push(own);
        }
        if let Some(outcome) = ended {
            answer_unanswered(operations, outcome);
        }
        // A policy remembers no more than this, so a turn need not either.
        let excess = operations.len().saturating_sub(MAX_RETAINED_OPERATIONS);
        operations.drain(..excess);
    }

    /// Accepts the prompt `request_id` asked for: on version 2, answers it
    /// with a fresh message id, echoes `echo` as that message, and reports
    /// the turn running. Does nothing on version 1, or once accepted.
    ///
    /// The echo is the message as the model reads it. Version 2 lets the
    /// agent own that content; what matters is that it goes by the id the
    /// answer named.
    ///
    /// # Errors
    ///
    /// Returns what the sink said when a frame could not be delivered.
    pub fn accept<Transport>(
        &self,
        handles: &PromptHandles<Transport>,
        request_id: Option<&RequestId>,
        echo: &str,
    ) -> Result<(), String> {
        if handles.connection.borrow().protocol_version != ProtocolVersion::V2 || self.0.borrow().accepted.is_some() {
            return Ok(());
        }
        let accepted = Accepted {
            session_id: handles.session.session_id.as_str().to_owned(),
            message_id: generate_message_id(handles.host.entropy.as_ref()),
        };
        handles
            .writer
            .lock()
            .write_response(request_id, &v2::prompt_response(&accepted.message_id))?;
        if let Some(hosted) = &handles.connection.borrow().hosted {
            let _ = hosted.accepted_message_id.set(accepted.message_id.clone());
        }
        self.0.borrow_mut().accepted = Some(accepted.clone());
        let echo = v2::update(&Update::UserMessageChunk {
            message_id: &accepted.message_id,
            text: echo,
        });
        report(&handles.writer, &accepted.session_id, &echo)?;
        report(
            &handles.writer,
            &accepted.session_id,
            &v2::state_update(TurnState::Running),
        )
    }

    /// The turn now waits on the person, such as for a permission answer.
    /// The first open wait reports `requires_action`.
    pub fn begin_person_wait(&self, writer: &SharedWriter) {
        let mut state = self.0.borrow_mut();
        state.person_waits += 1;
        let Some(accepted) = state.accepted.clone().filter(|_| state.person_waits == 1) else {
            return;
        };
        drop(state);
        let _ = report(
            writer,
            &accepted.session_id,
            &v2::state_update(TurnState::RequiresAction),
        );
    }

    /// A wait on the person ended. The last one reports `running` when the
    /// turn `resumes`; a turn that is ending reports `idle` instead, when it
    /// ends.
    pub fn end_person_wait(&self, writer: &SharedWriter, resumes: bool) {
        let mut state = self.0.borrow_mut();
        state.person_waits = state.person_waits.saturating_sub(1);
        let Some(accepted) = state.accepted.clone().filter(|_| state.person_waits == 0 && resumes) else {
            return;
        };
        drop(state);
        let _ = report(writer, &accepted.session_id, &v2::state_update(TurnState::Running));
    }

    /// How the request for a turn that ended with `outcome` is answered, in
    /// `version`.
    #[must_use]
    pub fn answer<'outcome>(
        &self,
        version: ProtocolVersion,
        outcome: &'outcome TerminalOutcome,
    ) -> PromptAnswer<'outcome> {
        let accepted = self.0.borrow().accepted.clone();
        match (version, accepted) {
            (ProtocolVersion::V1, _) => PromptAnswer::Respond(held_answer(version, outcome)),
            (ProtocolVersion::V2, None) => PromptAnswer::Respond(unaccepted_answer(outcome)),
            (ProtocolVersion::V2, Some(accepted)) => PromptAnswer::Report {
                session_id: accepted.session_id,
                message_id: accepted.message_id,
                state: ended_state(outcome),
            },
        }
    }
}

/// How a turn's request is answered once the turn ended.
#[derive(Debug)]
pub enum PromptAnswer<'outcome> {
    /// The request is answered now, with this result or this error.
    Respond(Result<serde_json::Value, RpcError>),
    /// The request was answered when its message was accepted; the end is
    /// this `state_update` for `session_id`.
    Report {
        /// The session the turn ran in.
        session_id: String,
        /// The id the accepted message goes by, which a replay answers with.
        message_id: String,
        /// How the turn ended.
        state: TurnState<'outcome>,
    },
}

impl PromptAnswer<'_> {
    /// Writes this answer to `id`'s client.
    ///
    /// # Errors
    ///
    /// Returns what the sink said when the frame could not be delivered.
    pub fn publish(&self, writer: &SharedWriter, id: Option<&RequestId>) -> Result<(), String> {
        self.publish_with_hosted(writer, id, None)
    }

    pub(crate) fn publish_with_hosted(
        &self,
        writer: &SharedWriter,
        id: Option<&RequestId>,
        metadata: Option<serde_json::Value>,
    ) -> Result<(), String> {
        match self {
            Self::Respond(Ok(result)) => writer.lock().write_response(id, result),
            Self::Respond(Err(error)) => writer.lock().write_error(id, error),
            Self::Report { session_id, state, .. } => {
                report_with_metadata(writer, session_id, &v2::state_update(*state), metadata)
            }
        }
    }

    /// What an execution policy records so that a retry of the same request
    /// is answered the way this one was: on version 2, the accepted message's
    /// id rather than how the turn ended.
    ///
    /// # Errors
    ///
    /// The error the request was answered with, which a retry is answered
    /// with too.
    pub fn replayable(&self) -> Result<serde_json::Value, RpcError> {
        match self {
            Self::Respond(answer) => answer.clone(),
            Self::Report { message_id, .. } => Ok(v2::prompt_response(message_id)),
        }
    }
}

/// Answers every operation still waiting on a turn that was given up: it was
/// stopped, and a retry does not run it again.
pub(crate) fn give_up(operations: &mut [TurnOperation]) {
    answer_unanswered(operations, &TerminalOutcome::StopReason(StopReason::Cancelled));
}

/// Answers each operation still waiting on a turn that ended as `outcome`.
/// Such an operation is a version 1 one: a version 2 prompt is answered when
/// its message is accepted.
fn answer_unanswered(operations: &mut [TurnOperation], outcome: &TerminalOutcome) {
    for operation in operations.iter_mut().filter(|operation| operation.answer.is_none()) {
        operation.answer = Some(store_answer(held_answer(ProtocolVersion::V1, outcome)));
    }
}

/// The answer to a prompt a revision holds open until its turn ends.
fn held_answer(version: ProtocolVersion, outcome: &TerminalOutcome) -> Result<serde_json::Value, RpcError> {
    let (reason, usage) = match outcome {
        TerminalOutcome::StopReason(reason) => (*reason, None),
        TerminalOutcome::StopReasonWithUsage(reason, usage) => (*reason, Some(*usage)),
        TerminalOutcome::Response(response) => return Ok(response.clone()),
        TerminalOutcome::RpcError(error) => return Err(error.clone()),
    };
    wire::prompt_response(version, reason, usage).ok_or_else(|| {
        RpcError::new(
            error_code::INTERNAL_ERROR,
            "this revision answers a prompt when its message is accepted",
        )
    })
}

/// The answer to a version 2 prompt whose message was never accepted.
///
/// Before acceptance a failure is an error response, and a cancelled prompt
/// is `-32800`. A recorded response is a retry being answered as the first
/// attempt was. A turn that ended any other way without accepting its
/// message is a fault here: the client was never given an id to follow.
fn unaccepted_answer(outcome: &TerminalOutcome) -> Result<serde_json::Value, RpcError> {
    match outcome {
        TerminalOutcome::Response(response) => Ok(response.clone()),
        TerminalOutcome::RpcError(error) => Err(error.clone()),
        TerminalOutcome::StopReason(StopReason::Cancelled)
        | TerminalOutcome::StopReasonWithUsage(StopReason::Cancelled, _) => {
            Err(RpcError::new(error_code::REQUEST_CANCELLED, "Request cancelled"))
        }
        TerminalOutcome::StopReason(_) | TerminalOutcome::StopReasonWithUsage(..) => Err(RpcError::new(
            error_code::INTERNAL_ERROR,
            "the turn ended before its message was accepted",
        )),
    }
}

/// The idle state a version 2 turn that ended with `outcome` reports.
///
/// Version 2 reports a cancellation as `cancelled`, never as an error.
fn ended_state(outcome: &TerminalOutcome) -> TurnState<'_> {
    match outcome {
        TerminalOutcome::StopReason(reason) => TurnState::Ended {
            reason: *reason,
            usage: None,
        },
        TerminalOutcome::StopReasonWithUsage(reason, usage) => TurnState::Ended {
            reason: *reason,
            usage: Some(*usage),
        },
        TerminalOutcome::RpcError(error) if error.code == error_code::REQUEST_CANCELLED => TurnState::Ended {
            reason: StopReason::Cancelled,
            usage: None,
        },
        TerminalOutcome::RpcError(error) => TurnState::Failed {
            code: error.code,
            message: &error.message,
            data: error.data.as_ref(),
        },
        TerminalOutcome::Response(_) => TurnState::Ended {
            reason: StopReason::EndTurn,
            usage: None,
        },
    }
}

/// Sends one version 2 update to `session_id`'s client.
fn report(writer: &SharedWriter, session_id: &str, update_json: &str) -> Result<(), String> {
    report_with_metadata(writer, session_id, update_json, None)
}

fn report_with_metadata(
    writer: &SharedWriter,
    session_id: &str,
    update_json: &str,
    metadata: Option<serde_json::Value>,
) -> Result<(), String> {
    let mut params: serde_json::Value =
        serde_json::from_str(&v2::session_update(session_id, update_json)).map_err(|error| error.to_string())?;
    if let Some(metadata) = metadata {
        params["update"]["_meta"]["libtrogonai/hosted"] = metadata;
        crate::hosted::bound_response(&mut params["update"]);
    }
    writer.lock().write_notification("session/update", &params)
}
