//! Answering an MCP server's mid-call question over ACP.
//!
//! # Implementation notes

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::{self, Either};

use trogonai_harness_host::{Clock, Timer};
use trogonai_harness_mcp::call_result::{InputOrigin, InputRequired, LegacyUrlAcceptTransition};
use trogonai_harness_mcp::elicitation::{
    self, AcpProjectionScope, Action, Capabilities, Mode, RequestState, Transition, Wire, canonical_response,
    decide_transition, parse_request, project_to_acp_create_params, validate_response,
};
use trogonai_harness_mcp::mrtr::{self, RequestPayload};
use trogonai_harness_mcp::runtime::{ContinuationTerminal, ElicitationRuntime, InputResponder, RuntimeError};
use trogonai_harness_mcp::stdio::elapsed_millis;
use trogonai_harness_types::{SessionId, ToolCallId};

use crate::hooks::{InputWait, Wait, WaitKind, WaitOutcome};
use crate::jsonrpc::RequestId;
use crate::legacy_url::{LegacyUrlSink, PendingLegacyUrls};
use crate::outbound::{OutboundKind, OutboundResponse};
use crate::prompt::context::AcpContext;
use crate::prompt::elicitation_binding::AcpElicitationScope;
use crate::prompt::elicitation_message::acp_elicitation_message;
use crate::prompt::elicitation_url_id::AcpUrlElicitationId;
use crate::prompt_seam::PromptHandles;

/// How long a legacy URL reservation is held past its confirmation, before
/// [`AcpElicitationResponder::drop`] releases whatever an interrupted call
/// never got to finish.
struct LegacyUrlReservation {
    pending: Rc<PendingLegacyUrls>,
    acp_id: String,
    retained: Cell<bool>,
}

impl LegacyUrlReservation {
    /// Keeps the reservation past this call, because the server has not yet
    /// said the interaction finished.
    fn retain(&self) {
        self.retained.set(true);
    }
}

impl Drop for LegacyUrlReservation {
    fn drop(&mut self) {
        if !self.retained.get() {
            self.pending.remove(&self.acp_id);
        }
    }
}

/// Answers what an MCP server asks in the middle of a dynamic tool call, by
/// putting the question to the ACP client this turn is running on.
///
/// One of these is built for one tool call, and every question that call's server asks while it
/// runs is put through it.
pub struct AcpElicitationResponder<Transport> {
    turn: Rc<RefCell<AcpContext<Transport>>>,
    tool_call_id: ToolCallId,
    operation_cancel_flag: Option<Arc<AtomicBool>>,
    runtime: RefCell<Option<Rc<dyn ElicitationRuntime>>>,
    capabilities: Capabilities,
    accepted_url_ids: RefCell<Vec<AcpUrlElicitationId>>,
    accepted_legacy_urls: RefCell<Vec<AcpUrlElicitationId>>,
}

impl<Transport> AcpElicitationResponder<Transport> {
    /// A responder for `turn`'s client, when it can render at least one
    /// elicitation mode.
    #[must_use]
    pub fn for_client(
        turn: Rc<RefCell<AcpContext<Transport>>>,
        tool_call_id: ToolCallId,
        operation_cancel_flag: Option<Arc<AtomicBool>>,
        runtime: Option<Rc<dyn ElicitationRuntime>>,
    ) -> Option<Self> {
        let capabilities = turn.borrow().handles().connection.borrow().client_elicitation;
        if !capabilities.any() {
            return None;
        }
        Some(Self {
            turn,
            tool_call_id,
            operation_cancel_flag,
            runtime: RefCell::new(runtime),
            capabilities,
            accepted_url_ids: RefCell::new(Vec::new()),
            accepted_legacy_urls: RefCell::new(Vec::new()),
        })
    }

    pub(super) fn bind_runtime(&self, runtime: Rc<dyn ElicitationRuntime>) {
        *self.runtime.borrow_mut() = Some(runtime);
    }

    /// The client's elicitation capabilities as they stand right now, which
    /// may have moved since [`Self::for_client`] captured [`Self::capabilities`].
    fn live_capabilities(&self) -> Capabilities {
        self.turn.borrow().handles().connection.borrow().client_elicitation
    }

    /// Puts one question to the client and returns its answer, canonicalized
    /// to the shape the server that asked it will accept.
    ///
    /// Reserves an outbound id, sends `elicitation/create`, and unconditionally releases the
    /// reservation on any error; see the module's implementation notes for why that is safe.
    async fn request_one(
        &self,
        origin: &InputOrigin<'_>,
        input_request: &elicitation::Request,
    ) -> Result<String, RuntimeError> {
        let handles = self.turn.borrow().handles().clone();
        let session_id = self.turn.borrow().session_id().clone();

        let outbound_id = handles
            .outbound
            .begin(OutboundKind::Elicitation)
            .ok_or_else(|| RuntimeError::failed("too many questions are already waiting on the client"))?;

        let result = self
            .request_one_reserved(&handles, &session_id, outbound_id, origin, input_request)
            .await;

        if result.is_err() {
            handles.outbound.cancel(outbound_id);
            let _ = handles
                .outbound
                .await_response(outbound_id, OutboundKind::Elicitation)
                .await;
        }

        result
    }

    /// The body of [`Self::request_one`], once an outbound id is reserved.
    async fn request_one_reserved(
        &self,
        handles: &PromptHandles<Transport>,
        session_id: &SessionId,
        outbound_id: u64,
        origin: &InputOrigin<'_>,
        input_request: &elicitation::Request,
    ) -> Result<String, RuntimeError> {
        let url_id = (input_request.mode == Mode::Url).then(|| AcpUrlElicitationId::of_outbound(outbound_id));

        let legacy_source_id = if origin.wire.is_legacy() && input_request.mode == Mode::Url {
            Some(
                input_request
                    .elicitation_id
                    .as_deref()
                    .ok_or_else(|| RuntimeError::failed("a legacy url question arrived without an elicitation id"))?,
            )
        } else {
            None
        };

        let legacy_reservation = if let Some(source_id) = legacy_source_id {
            let url_id_str = url_id
                .as_ref()
                .expect("a legacy url question is always a url request")
                .as_str();
            let reserved = handles.legacy_urls.reserve(
                origin,
                source_id,
                url_id_str,
                session_id.as_str(),
                self.tool_call_id.as_str(),
            );
            if !reserved {
                return Err(RuntimeError::failed("this url question is already being tracked"));
            }
            if let Some(runtime) = self.runtime.borrow().as_deref() {
                let sink = LegacyUrlSink::new(Rc::clone(&handles.legacy_urls), handles.writer.clone());
                runtime.reconcile_legacy_url_completion(origin, source_id, &sink);
            }
            Some(LegacyUrlReservation {
                pending: Rc::clone(&handles.legacy_urls),
                acp_id: url_id_str.to_owned(),
                retained: Cell::new(false),
            })
        } else {
            None
        };

        let display_message = acp_elicitation_message(origin.server_name, input_request)
            .map_err(|error| RuntimeError::failed(error.to_string()))?;

        let limits = elicitation::Limits::default();
        let params_json = project_to_acp_create_params(
            input_request,
            AcpProjectionScope::Session {
                session_id: session_id.as_str(),
                tool_call_id: Some(self.tool_call_id.as_str()),
            },
            url_id.as_ref().map(AcpUrlElicitationId::as_str),
            Some(&display_message),
            &limits,
        )
        .map_err(|error| RuntimeError::failed(error.to_string()))?;

        let params_value: serde_json::Value =
            serde_json::from_str(&params_json).map_err(|error| RuntimeError::failed(error.to_string()))?;
        let outbound_request_id = i64::try_from(outbound_id)
            .map_err(|_| RuntimeError::failed("the outbound request id does not fit a json number"))?;
        let mut wait = self.input_wait(
            outbound_id,
            origin,
            input_request,
            &display_message,
            WaitOutcome::Failed,
        );
        handles
            .writer
            .lock()
            .write_request(
                &RequestId::Integer(outbound_request_id),
                "elicitation/create",
                &params_value,
            )
            .map_err(RuntimeError::failed)?;

        let abandoned = |handles: &PromptHandles<Transport>| {
            if self.abandoned_by_caller(origin) {
                WaitOutcome::Cancelled
            } else if elapsed_millis(handles.host.clock.as_ref()) >= origin.deadline_ms {
                WaitOutcome::TimedOut
            } else {
                WaitOutcome::Cancelled
            }
        };
        handles.lifecycle.begin_person_wait(&handles.writer);
        let response = self.await_elicitation_response(handles, outbound_id, origin).await;
        // An abandoned question leaves the turn running unless the turn
        // itself was cancelled, which reports idle when it ends.
        handles
            .lifecycle
            .end_person_wait(&handles.writer, !handles.session.cancel_token.is_cancelled());
        let Some(response) = response else {
            settle(&mut wait, abandoned(handles));
            return Err(RuntimeError::failed("cancelled"));
        };
        if response.cancelled {
            settle(&mut wait, abandoned(handles));
            return Err(RuntimeError::failed("cancelled"));
        }
        if response.error_json.is_some() {
            return Err(RuntimeError::failed("the client answered with an error"));
        }
        let Some(result_value) = response.result_json else {
            return Err(RuntimeError::failed("the client's answer carried no result"));
        };
        let result_json = result_value.to_string();

        let projected_request =
            parse_request(Wire::Acp, &params_json, &limits).map_err(|error| RuntimeError::failed(error.to_string()))?;
        let canonical = canonical_response(&projected_request, &result_json, &limits)
            .map_err(|error| RuntimeError::failed(error.to_string()))?;
        let action = validate_response(&projected_request, &canonical, &limits)
            .map_err(|error| RuntimeError::failed(error.to_string()))?;

        let witness = self
            .runtime
            .borrow()
            .as_deref()
            .and_then(|runtime| runtime.input_identity_witness(origin.server_name));
        let scope = AcpElicitationScope::new(session_id, &self.tool_call_id);
        let transition = decide_transition(
            RequestState::Pending,
            &scope.expected(origin),
            &scope.answered(origin, witness),
            elapsed_millis(handles.host.clock.as_ref()),
            witness.is_some(),
        );
        if matches!(transition, Transition::Reject(_)) {
            return Err(RuntimeError::failed(
                "the answer no longer matches the question that was asked",
            ));
        }
        settle(
            &mut wait,
            match action {
                Action::Accept => WaitOutcome::Accepted,
                Action::Decline => WaitOutcome::Denied,
                Action::Cancel => WaitOutcome::Cancelled,
                Action::Unknown => WaitOutcome::Failed,
            },
        );

        if input_request.mode == Mode::Url && action == Action::Accept {
            if legacy_source_id.is_some() {
                let runtime = self.runtime.borrow();
                let runtime = runtime
                    .as_deref()
                    .ok_or_else(|| RuntimeError::failed("no mcp runtime to accept the completion"))?;
                let sink = LegacyUrlSink::new(Rc::clone(&handles.legacy_urls), handles.writer.clone());
                let url_id_str = url_id
                    .as_ref()
                    .expect("a legacy url question is always a url request")
                    .as_str();
                let accept_result = runtime
                    .accept_legacy_url_completion(origin, url_id_str, &sink)
                    .ok_or_else(|| RuntimeError::failed("no mcp runtime to accept the completion"))?;
                if matches!(accept_result, LegacyUrlAcceptTransition::AwaitingCompletion) {
                    self.accepted_legacy_urls
                        .borrow_mut()
                        .push(url_id.expect("a legacy url question is always a url request"));
                    if let Some(reservation) = &legacy_reservation {
                        reservation.retain();
                    }
                }
            } else {
                self.accepted_url_ids
                    .borrow_mut()
                    .push(url_id.expect("a url accept is always a url request"));
            }
        }

        Ok(canonical)
    }

    fn input_wait(
        &self,
        request_id: u64,
        origin: &InputOrigin<'_>,
        input_request: &elicitation::Request,
        prompt: &str,
        outcome: WaitOutcome,
    ) -> Option<Wait> {
        let turn = self.turn.borrow();
        let hooks = turn.handles().hooks.as_ref()?;
        let mut wait = hooks.input_wait(
            turn.session_id().clone(),
            turn.turn_id(),
            &self.tool_call_id,
            InputWait {
                kind: match input_request.mode {
                    Mode::Url => WaitKind::McpUrl,
                    _ => WaitKind::McpForm,
                },
                request_id,
                server: origin.server_name,
                prompt,
                schema_json: input_request.requested_schema_json.as_deref(),
            },
        );
        wait.settle(outcome);
        Some(wait)
    }

    fn abandoned_by_caller(&self, origin: &InputOrigin<'_>) -> bool {
        origin
            .lifecycle_cancel_flag
            .is_some_and(|flag| flag.load(Ordering::Acquire))
            || self
                .operation_cancel_flag
                .as_deref()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
    }

    /// Awaits the client's answer to `outbound_id`, unless the question's
    /// deadline passes or it is cancelled from either source first.
    async fn await_elicitation_response(
        &self,
        handles: &PromptHandles<Transport>,
        outbound_id: u64,
        origin: &InputOrigin<'_>,
    ) -> Option<OutboundResponse> {
        let response = Box::pin(handles.outbound.await_response(outbound_id, OutboundKind::Elicitation));
        let abandonment = Box::pin(wait_for_elicitation_abandonment(
            origin.deadline_ms,
            origin.lifecycle_cancel_flag,
            self.operation_cancel_flag.as_deref(),
            handles.host.clock.as_ref(),
            handles.host.timer.as_ref(),
        ));

        match future::select(response, abandonment).await {
            Either::Left((response, _)) => response,
            Either::Right(((), response)) => {
                handles.outbound.cancel(outbound_id);
                response.await
            }
        }
    }

    /// Reports how a run of questions ended, matching `elicitation/complete`
    /// notices to accepted URLs and releasing legacy reservations abandoned
    /// rather than finished.
    fn finish_url_elicitations(&self, outcome: ContinuationTerminal) {
        let handles = self.turn.borrow().handles().clone();
        for id in self.accepted_url_ids.borrow_mut().drain(..) {
            if matches!(outcome, ContinuationTerminal::Completed) {
                let mut params = serde_json::Map::new();
                params.insert(
                    "elicitationId".to_owned(),
                    serde_json::Value::String(id.as_str().to_owned()),
                );
                let params = serde_json::Value::Object(params);
                let _ = handles
                    .writer
                    .lock()
                    .write_notification("elicitation/complete", &params);
            }
        }
        for accepted in self.accepted_legacy_urls.borrow_mut().drain(..) {
            if !matches!(outcome, ContinuationTerminal::Completed) {
                handles.legacy_urls.remove(accepted.as_str());
            }
        }
    }
}

fn settle(wait: &mut Option<Wait>, outcome: WaitOutcome) {
    if let Some(wait) = wait {
        wait.settle(outcome);
    }
}

/// Sleeps in flat ten-millisecond ticks until `deadline_ms` passes or either
/// cancel flag is set.
async fn wait_for_elicitation_abandonment(
    deadline_ms: i64,
    lifecycle_cancel_flag: Option<&AtomicBool>,
    operation_cancel_flag: Option<&AtomicBool>,
    clock: &dyn Clock,
    timer: &dyn Timer,
) {
    const POLL_INTERVAL: Duration = Duration::from_millis(10);
    loop {
        if elapsed_millis(clock) >= deadline_ms {
            return;
        }
        if lifecycle_cancel_flag.is_some_and(|flag| flag.load(Ordering::Acquire))
            || operation_cancel_flag.is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            return;
        }
        timer.sleep(POLL_INTERVAL).await;
    }
}

#[async_trait(?Send)]
impl<Transport> InputResponder for AcpElicitationResponder<Transport> {
    fn capabilities(&self) -> Capabilities {
        self.capabilities
    }

    /// Answers every question in `required`, in order, short-circuiting the
    /// rest of the batch with `{"action":"cancel"}` once one of them is.
    async fn respond(&self, origin: &InputOrigin<'_>, required: &InputRequired) -> Result<String, RuntimeError> {
        let limits = mrtr::Limits::default();
        let requests = mrtr::parse_request_json_for_wire(&required.input_requests_json, origin.wire, &limits)
            .map_err(|error| RuntimeError::failed(error.to_string()))?;
        if requests.is_empty() {
            return Err(RuntimeError::failed("the server asked nothing to answer"));
        }

        let mut out = String::from("{");
        let mut cancelled = false;
        for (index, one) in requests.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            let response_json = if cancelled {
                "{\"action\":\"cancel\"}".to_owned()
            } else {
                let RequestPayload::ElicitationCreate(input_request) = &one.payload else {
                    return Err(RuntimeError::failed(
                        "the server asked something other than an elicitation",
                    ));
                };
                if !self.live_capabilities().supports(input_request.mode) {
                    return Err(RuntimeError::failed("the client does not offer this elicitation mode"));
                }
                let direct = self.request_one(origin, input_request).await?;
                if direct == "{\"action\":\"cancel\"}" {
                    cancelled = true;
                }
                direct
            };
            out.push_str(&serde_json::to_string(&one.key).expect("a string always serializes"));
            out.push(':');
            out.push_str(&response_json);
        }
        out.push('}');
        Ok(out)
    }

    fn continuation_terminal(&self, _origin: &InputOrigin<'_>, terminal: ContinuationTerminal) {
        self.finish_url_elicitations(terminal);
    }
}

impl<Transport> Drop for AcpElicitationResponder<Transport> {
    /// Releases any legacy URL reservation a call left behind without ever
    /// reaching [`InputResponder::continuation_terminal`].
    fn drop(&mut self) {
        let legacy_urls = Rc::clone(&self.turn.borrow().handles().legacy_urls);
        for accepted in self.accepted_legacy_urls.borrow().iter() {
            legacy_urls.remove(accepted.as_str());
        }
    }
}

#[cfg(test)]
mod tests;
