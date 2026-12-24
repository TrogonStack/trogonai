//! Answering the questions a legacy server puts to the runtime in the middle of a call.
//!
//! On the legacy wires a server may interrupt the call it is answering to ask
//! whoever is driving the runtime something. The answer has to reach the call it
//! interrupted, so every frame that goes past is read for the identifiers an
//! answer would name, and those are written down before the question is put:
//! a server that finishes fast can say so before the runtime is even done asking.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;
use trogonai_harness_host::Clock;

use crate::contract::ResponseObserver;
use crate::elicitation::{self, Limits, Mode, Request, UrlRequired};
use crate::legacy_server_request::{legacy_server_request_error, valid_legacy_server_request_id};
use crate::legacy_streamable_http::ServerRequestRouter;
use crate::runtime::InputResponder;
use crate::server_runtime::connection::elicitation_deadline_ms;
use crate::server_runtime::legacy_elicitation::LegacyElicitationContext;
use crate::server_runtime::legacy_url_registry::RegisterError;
use crate::stdio::elapsed_millis;

mod constants;
use constants::{ELICITATION_METHOD, INVALID_RESPONSE, MAX_SERVER_REQUEST_BYTES, MAX_SERVER_REQUESTS_PER_CALL};

/// Why a server-sent request was not read far enough to be refused politely.
///
/// Anything else is answered with a JSON-RPC error naming the request, because
/// a server that asked something deserves to be told no. These two cannot be:
/// there is no id to answer to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum ServerRequestError {
    /// Longer than the runtime will read.
    #[error("the server request frame is larger than trogonai will read")]
    FrameTooLarge,
    /// Not a JSON object with an id in it.
    #[error("the server request frame is not readable JSON")]
    InvalidJson,
}

/// Writes down the identifier a question the runtime is about to put will answer to.
///
/// This runs while the frame is still being read, ahead of the question being
/// put, so that a completion arriving in the gap has somewhere to land. A frame
/// that turns out not to ask for a URL has nothing to write down, and neither
/// does one the runtime cannot read: it will be refused later, where refusing is done.
///
/// # Errors
///
/// Returns why the identifier could not be written down.
pub fn prepare_server_request(context: &LegacyElicitationContext<'_>, frame: &str) -> Result<(), RegisterError> {
    let Some(request) = url_request_in_frame(context, frame) else {
        return Ok(());
    };
    let Some(id) = request.elicitation_id.as_deref() else {
        return Ok(());
    };
    context.register_completion_candidates(&[id])
}

/// Writes down the identifiers a refusal asking for URLs will answer to.
///
/// A `2025-11-25` server asks for URLs by refusing the call with an error
/// carrying them, so the identifiers to expect are read off the way past
/// rather than off a question the runtime put.
///
/// # Errors
///
/// Returns why the identifiers could not be written down.
pub fn observe_response(context: &LegacyElicitationContext<'_>, response: &Value) -> Result<(), RegisterError> {
    let Some(required) = url_required_in_response(context, response) else {
        return Ok(());
    };
    let ids: Vec<&str> = required
        .requests
        .iter()
        .filter_map(|request| request.elicitation_id.as_deref())
        .collect();
    context.register_completion_candidates(&ids)
}

/// Answers one question a server put, or refuses it.
///
/// The person's own, longer budget applies while they are being asked, so the
/// call's deadline is held still across the wait and set running again from
/// whenever the answer came in.
///
/// Whether this question is still about anything is checked twice, before the
/// question and after the answer, because a reconnect or a re-authentication
/// in between makes the answer an answer to a different call.
///
/// A call with nobody to ask offers no mode at all, so a question is refused as one nobody can
/// answer before it is ever refused for having nobody to ask.
///
/// # Errors
///
/// Returns why the frame could not be read far enough to refuse it properly.
pub async fn handle_server_request(
    context: &LegacyElicitationContext<'_>,
    clock: &dyn Clock,
    frame: &str,
) -> Result<String, ServerRequestError> {
    handle_server_request_inner(context, clock, frame, None).await
}

async fn handle_server_request_inner(
    context: &LegacyElicitationContext<'_>,
    clock: &dyn Clock,
    frame: &str,
    cancelled: Option<&AtomicBool>,
) -> Result<String, ServerRequestError> {
    if frame.len() > MAX_SERVER_REQUEST_BYTES {
        return Err(ServerRequestError::FrameTooLarge);
    }
    let parsed: Value = serde_json::from_str(frame).map_err(|_| ServerRequestError::InvalidJson)?;
    let object = parsed.as_object().ok_or(ServerRequestError::InvalidJson)?;
    let id = object.get("id").ok_or(ServerRequestError::InvalidJson)?;
    if !valid_legacy_server_request_id(id) {
        return Ok(legacy_server_request_error(&Value::Null, -32600, "Invalid request id"));
    }
    if context.count_request() >= MAX_SERVER_REQUESTS_PER_CALL {
        return Ok(legacy_server_request_error(
            id,
            -32603,
            "Elicitation request limit exceeded",
        ));
    }
    let method = object.get("method").ok_or(ServerRequestError::InvalidJson)?;
    if method.as_str() != Some(ELICITATION_METHOD) {
        return Ok(legacy_server_request_error(id, -32601, "Method not found"));
    }
    let Some(params_json) = object.get("params").and_then(render) else {
        return Ok(legacy_server_request_error(id, -32602, "Invalid params"));
    };
    let Ok(request) = elicitation::parse_request(context.wire(), &params_json, &Limits::default()) else {
        return Ok(legacy_server_request_error(id, -32602, "Invalid params"));
    };
    if !context.capabilities().supports(request.mode) {
        return Ok(legacy_server_request_error(id, -32602, "Unsupported elicitation mode"));
    }
    let Some(responder) = context.responder() else {
        return Ok(legacy_server_request_error(id, -32602, "Elicitation unavailable"));
    };
    context.begin_input_wait(elicitation_deadline_ms(clock));
    let answered = ask(context, responder, id, &params_json, &request, cancelled).await;
    context.end_input_wait(elapsed_millis(clock));
    Ok(answered)
}

/// Puts the question and turns what came back into a frame for the server.
async fn ask(
    context: &LegacyElicitationContext<'_>,
    responder: &dyn InputResponder,
    id: &Value,
    params_json: &str,
    request: &Request,
    cancelled: Option<&AtomicBool>,
) -> String {
    if !context.binding_current() {
        return legacy_server_request_error(id, -32603, "Elicitation owner changed");
    }
    let asked = crate::call_result::InputRequired {
        input_requests_json: format!(r#"{{"legacy":{{"method":"{ELICITATION_METHOD}","params":{params_json}}}}}"#),
        ..crate::call_result::InputRequired::default()
    };
    let origin = context.input_origin();
    let lifecycle_cancel_flag = origin.lifecycle_cancel_flag;
    let combined_cancel = AtomicBool::new(false);
    let origin = crate::call_result::InputOrigin {
        lifecycle_cancel_flag: Some(&combined_cancel),
        ..origin
    };
    let mut answer = Box::pin(responder.respond(&origin, &asked));
    let answer = futures_util::future::poll_fn(|cx| {
        combined_cancel.store(
            cancelled.is_some_and(|flag| flag.load(Ordering::Acquire))
                || lifecycle_cancel_flag.is_some_and(|flag| flag.load(Ordering::Acquire)),
            Ordering::Release,
        );
        answer.as_mut().poll(cx)
    })
    .await;
    let answer = match answer {
        Ok(answer) => answer,
        Err(error) => return legacy_server_request_error(id, -32603, &error.to_string()),
    };
    if !context.binding_current() {
        return legacy_server_request_error(id, -32603, "Elicitation owner changed");
    }
    let Some(response_json) = legacy_answer(&answer) else {
        return legacy_server_request_error(id, -32603, INVALID_RESPONSE);
    };
    if elicitation::validate_response(request, &response_json, &Limits::default()).is_err() {
        return legacy_server_request_error(id, -32603, INVALID_RESPONSE);
    }
    format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{response_json}}}"#)
}

/// The one answer inside what a responder handed back, rendered for the wire.
///
/// One question was put, so exactly one answer is expected under the key it
/// was put under; anything else is not an answer to it.
fn legacy_answer(answer: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(answer).ok()?;
    let object = parsed.as_object().filter(|object| object.len() == 1)?;
    render(object.get("legacy")?)
}

/// The URL question inside a frame, when the frame asks one.
fn url_request_in_frame(context: &LegacyElicitationContext<'_>, frame: &str) -> Option<Request> {
    if !context.watches_responses() {
        return None;
    }
    let parsed: Value = serde_json::from_str(frame).ok()?;
    let object = parsed.as_object()?;
    if object.get("jsonrpc")?.as_str()? != "2.0" {
        return None;
    }
    if !valid_legacy_server_request_id(object.get("id")?) {
        return None;
    }
    if object.get("method")?.as_str()? != ELICITATION_METHOD {
        return None;
    }
    let params_json = render(object.get("params")?)?;
    let request = elicitation::parse_request(context.wire(), &params_json, &Limits::default()).ok()?;
    (request.mode == Mode::Url).then_some(request)
}

/// The URLs a response is asking for, when it is asking for any.
fn url_required_in_response(context: &LegacyElicitationContext<'_>, response: &Value) -> Option<UrlRequired> {
    if !context.watches_responses() {
        return None;
    }
    let failure = response.as_object()?.get("error")?.as_object()?;
    if failure.get("code")?.as_i64()? != elicitation::LEGACY_URL_REQUIRED_ERROR_CODE {
        return None;
    }
    let data_json = render(failure.get("data")?)?;
    elicitation::parse_legacy_url_required(context.wire(), &data_json, &Limits::default()).ok()
}

/// One JSON value written back out the way it will go on the wire.
fn render(value: &Value) -> Option<String> {
    serde_json::to_string(value).ok()
}

/// Answers a legacy server's questions on behalf of one call.
///
/// The reader hands every server-sent request here. What comes back out of
/// [`ServerRequestRouter::route`] is the frame to put on the wire; the reader
/// holds the connection, so it does the sending.
#[derive(Clone, Copy)]
pub struct LegacyServerRequests<'call> {
    /// What the call being interrupted knows about elicitation.
    context: &'call LegacyElicitationContext<'call>,
    /// What the wait for a person's answer is timed against.
    clock: &'call dyn Clock,
}

impl std::fmt::Debug for LegacyServerRequests<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LegacyServerRequests")
            .field("context", self.context)
            .finish_non_exhaustive()
    }
}

impl<'call> LegacyServerRequests<'call> {
    /// Answers for the call `context` speaks for.
    #[must_use]
    pub const fn new(context: &'call LegacyElicitationContext<'call>, clock: &'call dyn Clock) -> Self {
        Self { context, clock }
    }
}

/// Shows a legacy server's answers to the call that is waiting for one.
///
/// Only `2025-11-25` answers a URL question through the response itself, so
/// this is only ever handed to the transport on that revision.
#[derive(Clone, Copy)]
pub struct LegacyResponses<'call> {
    /// The call whose answers these are.
    context: &'call LegacyElicitationContext<'call>,
}

impl std::fmt::Debug for LegacyResponses<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LegacyResponses")
            .field("context", self.context)
            .finish_non_exhaustive()
    }
}

impl<'call> LegacyResponses<'call> {
    /// Watches the answers to the call `context` speaks for.
    #[must_use]
    pub const fn new(context: &'call LegacyElicitationContext<'call>) -> Self {
        Self { context }
    }
}

impl ResponseObserver for LegacyResponses<'_> {
    type Error = RegisterError;

    fn observe(&self, response: &Value) -> Result<(), Self::Error> {
        observe_response(self.context, response)
    }
}

#[async_trait::async_trait(?Send)]
impl ServerRequestRouter for LegacyServerRequests<'_> {
    fn ready(&self, frame: &str) -> Result<(), String> {
        prepare_server_request(self.context, frame).map_err(|refusal| refusal.to_string())
    }

    async fn route(&self, frame: &str) -> Result<Option<String>, String> {
        handle_server_request(self.context, self.clock, frame)
            .await
            .map(Some)
            .map_err(|refusal| refusal.to_string())
    }

    async fn route_cancellable(&self, frame: &str, cancelled: &AtomicBool) -> Result<Option<String>, String> {
        let answer = handle_server_request_inner(self.context, self.clock, frame, Some(cancelled))
            .await
            .map_err(|refusal| refusal.to_string())?;
        Ok((!cancelled.load(Ordering::Acquire)).then_some(answer))
    }
}

#[cfg(test)]
mod tests;
