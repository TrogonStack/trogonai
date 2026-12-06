use tracing::{instrument, warn};
use trogon_semconv::span::A2A_SERVER_TASKS_RESUBSCRIBE;

use crate::constants::TASKS_RESUBSCRIBE_METHOD as METHOD;
use crate::server::handler::{A2aError, A2aExecutor};
use crate::server::wire::{
    encode_error_reply, encode_success_reply, is_notification, parse_request_params, publish_reply,
};

#[instrument(
    name = A2A_SERVER_TASKS_RESUBSCRIBE,
    skip(handler, headers, payload, reply_subject, nats)
)]
pub async fn handle<H, N>(
    handler: &H,
    headers: &async_nats::header::HeaderMap,
    payload: &[u8],
    reply_subject: Option<String>,
    nats: &N,
) where
    H: A2aExecutor,
    N: trogon_nats::PublishClient,
{
    if is_notification(headers) {
        return;
    }

    let Some(reply) = reply_subject else {
        warn!("SubscribeToTask received without reply subject; dropping");
        return;
    };

    let result = match parse_request_params::<serde_json::Value>(METHOD, headers, payload) {
        Err(_) => Err(A2aError::new(-32700, "Parse error")),
        Ok(raw) if raw.is_null() => Err(A2aError::new(-32602, "Invalid params: missing params")),
        Ok(raw) => match serde_json::from_value::<a2a::types::SubscribeToTaskRequest>(raw) {
            Err(e) => Err(A2aError::new(-32602, format!("Invalid params: {e}"))),
            Ok(params) => handler.tasks_resubscribe(params).await,
        },
    };
    let encoded = match result {
        // A2A v1 streams every SubscribeToTask frame as a StreamResponse, the
        // opening task snapshot included, so the snapshot names its variant.
        Ok(task) => encode_success_reply(headers, &a2a::event::StreamResponse::Task(task)),
        Err(e) => encode_error_reply(headers, e.code, e.message, None),
    };
    publish_reply(nats, &reply, encoded, "SubscribeToTask reply").await;
}

#[cfg(test)]
mod tests;
