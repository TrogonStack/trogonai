use std::fmt;
use std::time::Duration;

use axum::{
    Router,
    body::Bytes,
    extract::DefaultBodyLimit,
    extract::State,
    http::HeaderMap,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use tracing::{info, instrument, warn};
use trogon_nats::DottedNatsToken;
use trogon_nats::jetstream::{
    ClaimCheckPublisher, JetStreamContext, JetStreamPublisher, ObjectStorePut, PublishOutcome,
};
use trogon_semconv::span::LIVEKIT_WEBHOOK;
use trogon_std::time::EpochClock;
use trogon_std::{NonZeroDuration, SystemClock};

use super::LiveKitApiKey;
use super::LiveKitApiSecret;
use super::LiveKitConfig;
use super::LiveKitEventType;
use super::constants::{
    HEADER_AUTHORIZATION, HTTP_BODY_SIZE_MAX, NATS_HEADER_CREATED_AT, NATS_HEADER_EVENT_ID, NATS_HEADER_EVENT_TYPE,
    NATS_HEADER_REJECT_REASON,
};
use super::signature;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RejectReason {
    InvalidJson,
    MissingEventType,
    InvalidEventType,
}

impl RejectReason {
    fn as_str(self) -> &'static str {
        match self {
            Self::InvalidJson => "invalid_json",
            Self::MissingEventType => "missing_event_type",
            Self::InvalidEventType => "invalid_event_type",
        }
    }
}

fn outcome_to_status<E: fmt::Display>(outcome: PublishOutcome<E>) -> StatusCode {
    if outcome.is_ok() {
        info!("Published LiveKit event to NATS");
        StatusCode::OK
    } else {
        outcome.log_on_error("livekit");
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

async fn publish_unroutable<P: JetStreamPublisher, S: ObjectStorePut>(
    publisher: &ClaimCheckPublisher<P, S>,
    subject_prefix: &DottedNatsToken,
    reason: RejectReason,
    body: Bytes,
    ack_timeout: NonZeroDuration,
) -> StatusCode {
    let subject = format!("{subject_prefix}.unroutable");
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(NATS_HEADER_REJECT_REASON, reason.as_str());

    let outcome = publisher
        .publish_event(subject, headers, body, ack_timeout.into())
        .await;
    if outcome.is_ok() {
        StatusCode::OK
    } else {
        outcome.log_on_error("livekit.unroutable");
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

#[derive(Clone)]
struct AppState<P: JetStreamPublisher, S: ObjectStorePut, C: EpochClock> {
    publisher: ClaimCheckPublisher<P, S>,
    clock: C,
    api_key: LiveKitApiKey,
    api_secret: LiveKitApiSecret,
    subject_prefix: DottedNatsToken,
    token_leeway: NonZeroDuration,
    nats_ack_timeout: NonZeroDuration,
}

pub async fn provision<C: JetStreamContext>(js: &C, config: &LiveKitConfig) -> Result<(), C::Error> {
    js.get_or_create_stream(async_nats::jetstream::stream::Config {
        name: config.stream_name.to_string(),
        subjects: vec![format!("{}.>", config.subject_prefix)],
        max_age: config.stream_max_age.into(),
        ..Default::default()
    })
    .await?;

    let max_age_secs = Duration::from(config.stream_max_age).as_secs();
    let stream_name = config.stream_name.as_str();
    info!(stream = stream_name, max_age_secs, "JetStream stream ready");
    Ok(())
}

pub fn router<P: JetStreamPublisher, S: ObjectStorePut>(
    publisher: ClaimCheckPublisher<P, S>,
    config: &LiveKitConfig,
) -> Router {
    router_with_clock(publisher, config, SystemClock)
}

fn router_with_clock<P: JetStreamPublisher, S: ObjectStorePut, C: EpochClock>(
    publisher: ClaimCheckPublisher<P, S>,
    config: &LiveKitConfig,
    clock: C,
) -> Router {
    let state = AppState {
        publisher,
        clock,
        api_key: config.api_key.clone(),
        api_secret: config.api_secret.clone(),
        subject_prefix: config.subject_prefix.clone(),
        token_leeway: config.token_leeway,
        nats_ack_timeout: config.nats_ack_timeout,
    };

    Router::new()
        .route("/webhook", post(handle_webhook::<P, S, C>))
        .layer(DefaultBodyLimit::max(HTTP_BODY_SIZE_MAX.as_usize()))
        .with_state(state)
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// A header value LiveKit controls is only forwarded when it cannot corrupt the
/// NATS header block: non-empty printable ASCII with no whitespace.
fn header_safe(value: &str) -> Option<&str> {
    (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_graphic())).then_some(value)
}

/// `createdAt` is an int64, which protojson serializes as a string, but a number is accepted too.
fn created_at(parsed: &serde_json::Value) -> Option<String> {
    match parsed.get("createdAt")? {
        serde_json::Value::String(value) => Some(value.clone()),
        serde_json::Value::Number(value) => Some(value.to_string()),
        _ => None,
    }
}

#[instrument(
    name = LIVEKIT_WEBHOOK,
    skip_all,
    fields(
        event_type = tracing::field::Empty,
        event_id = tracing::field::Empty,
        subject = tracing::field::Empty,
    )
)]
async fn handle_webhook<P: JetStreamPublisher, S: ObjectStorePut, C: EpochClock>(
    State(state): State<AppState<P, S, C>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(token) = header_str(&headers, HEADER_AUTHORIZATION) else {
        warn!("Missing Authorization header");
        return StatusCode::UNAUTHORIZED.into_response();
    };

    if let Err(err) = signature::verify(
        token,
        &state.api_key,
        &state.api_secret,
        &body,
        state.clock.system_time(),
        state.token_leeway.into(),
    ) {
        warn!(error = %err, "LiveKit token validation failed");
        return StatusCode::UNAUTHORIZED.into_response();
    }

    let parsed: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(err) => {
            warn!(error = %err, "Failed to parse LiveKit webhook body as JSON");
            return publish_unroutable(
                &state.publisher,
                &state.subject_prefix,
                RejectReason::InvalidJson,
                body,
                state.nats_ack_timeout,
            )
            .await
            .into_response();
        }
    };

    let Some(raw_event_type) = parsed.get("event").and_then(|value| value.as_str()) else {
        warn!("Missing event in LiveKit webhook payload");
        return publish_unroutable(
            &state.publisher,
            &state.subject_prefix,
            RejectReason::MissingEventType,
            body,
            state.nats_ack_timeout,
        )
        .await
        .into_response();
    };

    let event_type = match LiveKitEventType::new(raw_event_type) {
        Ok(event_type) => event_type,
        Err(err) => {
            warn!(error = %err, "Invalid event in LiveKit webhook payload");
            return publish_unroutable(
                &state.publisher,
                &state.subject_prefix,
                RejectReason::InvalidEventType,
                body,
                state.nats_ack_timeout,
            )
            .await
            .into_response();
        }
    };

    let subject = format!("{}.{}", state.subject_prefix, event_type);
    let span = tracing::Span::current();
    span.record(trogon_semconv::attribute::EVENT_TYPE, event_type.as_str());
    span.record(trogon_semconv::attribute::SUBJECT, &subject);

    let mut nats_headers = async_nats::HeaderMap::new();
    nats_headers.insert(NATS_HEADER_EVENT_TYPE, event_type.as_str());

    if let Some(event_id) = parsed.get("id").and_then(|value| value.as_str()).and_then(header_safe) {
        span.record(trogon_semconv::attribute::EVENT_ID, event_id);
        nats_headers.insert(NATS_HEADER_EVENT_ID, event_id);
        nats_headers.insert(async_nats::header::NATS_MESSAGE_ID, event_id);
    }

    if let Some(created_at) = created_at(&parsed)
        && let Some(created_at) = header_safe(&created_at)
    {
        nats_headers.insert(NATS_HEADER_CREATED_AT, created_at);
    }

    let outcome = state
        .publisher
        .publish_event(subject, nats_headers, body, state.nats_ack_timeout.into())
        .await;

    outcome_to_status(outcome).into_response()
}

#[cfg(test)]
mod tests;
