use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    Router,
    body::Bytes,
    extract::DefaultBodyLimit,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
    routing::post,
};
use prost::Message;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tracing::{info, instrument, warn};
use trogon_nats::DottedNatsToken;
use trogon_nats::jetstream::{
    ClaimCheckPublisher, JetStreamContext, JetStreamPublisher, ObjectStorePut, PublishOutcome,
};
use trogon_semconv::span::ENROUTE_HOOK;
use trogon_std::time::EpochClock;
use trogon_std::{NonZeroDuration, SystemClock};

use super::constants::CONTENT_TYPE_PROTOBUF;
use super::constants::{
    HEADER_CONTENT_DIGEST, HEADER_SIGNATURE, HEADER_SIGNATURE_INPUT, HTTP_BODY_SIZE_MAX, NATS_HEADER_CALL,
    NATS_HEADER_REPO, SUBJECT_REF_PROPOSED, SUBJECT_REF_UPDATED,
};
use super::proto::{
    HookRequest, HookResponse, Judgement, PostReceiveResponse, PreReceiveResponse, RefCommand, RefJudgement, RepoKey,
    hook_request::Call, hook_response::Answer,
};
use super::signature::{self, SignedHeaders};
use super::{EnrouteConfig, EnrouteEndpoint, EnrouteHookKey};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HookKind {
    PreReceive,
    PostReceive,
}

impl HookKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::PreReceive => "pre_receive",
            Self::PostReceive => "post_receive",
        }
    }

    fn subject_suffix(self) -> &'static str {
        match self {
            Self::PreReceive => SUBJECT_REF_PROPOSED,
            Self::PostReceive => SUBJECT_REF_UPDATED,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Created,
    Updated,
    Deleted,
}

impl Change {
    fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Updated => "updated",
            Self::Deleted => "deleted",
        }
    }
}

/// One ref update, which is the unit consumers react to. A push of several refs is several events.
#[derive(Serialize)]
struct RefEvent<'a> {
    call: &'static str,
    repo: &'a str,
    actor: &'a str,
    refname: &'a str,
    change: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    old_object_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    new_object_id: Option<&'a str>,
    force: bool,
    push_options: &'a [String],
}

struct ValidCommand<'a> {
    command: &'a RefCommand,
    old: Option<&'a str>,
    new: Option<&'a str>,
    change: Change,
}

#[derive(Debug, thiserror::Error)]
enum InvalidHookError {
    #[error("hook has no repository key")]
    MissingRepo,
    #[error("a command has no refname")]
    MissingRefname,
    #[error("command for {0} carries neither an old nor a new object id")]
    NoObjectIds(String),
}

fn non_empty_id(id: &Option<super::proto::ObjectId>) -> Option<&str> {
    id.as_ref().map(|id| id.hex.as_str()).filter(|hex| !hex.is_empty())
}

fn validate<'a>(
    repo: &'a Option<RepoKey>,
    commands: &'a [RefCommand],
) -> Result<(&'a str, Vec<ValidCommand<'a>>), InvalidHookError> {
    let repo = repo
        .as_ref()
        .map(|repo| repo.key.as_str())
        .filter(|key| !key.is_empty())
        .ok_or(InvalidHookError::MissingRepo)?;
    let mut valid = Vec::with_capacity(commands.len());
    for command in commands {
        if command.refname.is_empty() {
            return Err(InvalidHookError::MissingRefname);
        }
        let old = non_empty_id(&command.old_object_id);
        let new = non_empty_id(&command.new_object_id);
        let change = match (old, new) {
            (None, Some(_)) => Change::Created,
            (Some(_), Some(_)) => Change::Updated,
            (Some(_), None) => Change::Deleted,
            (None, None) => return Err(InvalidHookError::NoObjectIds(command.refname.clone())),
        };
        valid.push(ValidCommand {
            command,
            old,
            new,
            change,
        });
    }
    Ok((repo, valid))
}

/// An id for one command of one signed delivery. The verified `Signature` value covers the
/// creation time and the body digest, so it is unique per delivery: only a replay of the exact
/// same signed request is dropped by JetStream's duplicate window. The same change delivered again
/// in a new request (a client retry, or a ref that moves A to B, back to A, and to B again) gets a
/// new id and is stored, so a change that lands is never lost to deduplication. Fields are length
/// prefixed so no two different tuples serialize to the same input.
fn dedup_id(
    signature: &str,
    kind: HookKind,
    repo: &str,
    refname: &str,
    old: Option<&str>,
    new: Option<&str>,
) -> String {
    let mut hasher = Sha256::new();
    for part in [
        signature,
        kind.as_str(),
        repo,
        refname,
        old.unwrap_or(""),
        new.unwrap_or(""),
    ] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// A value Enroute controls is only forwarded as a header when it cannot corrupt the NATS header
/// block: non-empty printable ASCII with no whitespace.
fn header_safe(value: &str) -> Option<&str> {
    (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_graphic())).then_some(value)
}

fn outcome_to_status<E: fmt::Display>(outcome: PublishOutcome<E>) -> Result<(), StatusCode> {
    if outcome.is_ok() {
        Ok(())
    } else {
        outcome.log_on_error("enroute");
        Err(StatusCode::INTERNAL_SERVER_ERROR)
    }
}

#[derive(Clone)]
struct AppState<P: JetStreamPublisher, S: ObjectStorePut, C: EpochClock> {
    publisher: ClaimCheckPublisher<P, S>,
    clock: C,
    endpoint: EnrouteEndpoint,
    public_keys: Arc<[EnrouteHookKey]>,
    subject_prefix: DottedNatsToken,
    timestamp_tolerance: NonZeroDuration,
    nats_ack_timeout: NonZeroDuration,
}

pub async fn provision<C: JetStreamContext>(js: &C, config: &EnrouteConfig) -> Result<(), C::Error> {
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
    config: &EnrouteConfig,
) -> Router {
    router_with_clock(publisher, config, SystemClock)
}

fn router_with_clock<P: JetStreamPublisher, S: ObjectStorePut, C: EpochClock>(
    publisher: ClaimCheckPublisher<P, S>,
    config: &EnrouteConfig,
    clock: C,
) -> Router {
    let state = AppState {
        publisher,
        clock,
        endpoint: config.endpoint.clone(),
        public_keys: config.public_keys.clone().into(),
        subject_prefix: config.subject_prefix.clone(),
        timestamp_tolerance: config.timestamp_tolerance,
        nats_ack_timeout: config.nats_ack_timeout,
    };

    Router::new()
        .route("/webhook", post(handle_hook::<P, S, C>))
        .layer(DefaultBodyLimit::max(HTTP_BODY_SIZE_MAX.as_usize()))
        .with_state(state)
}

/// A header that must appear exactly once. A repeated signature header is ambiguous, and an
/// attacker-supplied duplicate must not decide which copy is verified.
fn single_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    first.to_str().ok()
}

fn protobuf_response(answer: Answer) -> Response {
    let body = HookResponse { answer: Some(answer) }.encode_to_vec();
    let mut response = (StatusCode::OK, body).into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(CONTENT_TYPE_PROTOBUF));
    response
}

#[instrument(
    name = ENROUTE_HOOK,
    skip_all,
    fields(event_type = tracing::field::Empty)
)]
async fn handle_hook<P: JetStreamPublisher, S: ObjectStorePut, C: EpochClock>(
    State(state): State<AppState<P, S, C>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (Some(content_digest), Some(signature_input), Some(signature)) = (
        single_header(&headers, HEADER_CONTENT_DIGEST),
        single_header(&headers, HEADER_SIGNATURE_INPUT),
        single_header(&headers, HEADER_SIGNATURE),
    ) else {
        warn!("Missing or repeated Enroute signature header");
        return StatusCode::UNAUTHORIZED.into_response();
    };

    if let Err(err) = signature::verify(
        SignedHeaders {
            content_digest,
            signature_input,
            signature,
        },
        &state.endpoint,
        &state.public_keys,
        &body,
        state.clock.system_time(),
        state.timestamp_tolerance.into(),
    ) {
        warn!(error = %err, "Enroute signature verification failed");
        return StatusCode::UNAUTHORIZED.into_response();
    }

    let request = match HookRequest::decode(body.as_ref()) {
        Ok(request) => request,
        Err(err) => {
            warn!(error = %err, "Failed to decode Enroute hook request");
            return StatusCode::BAD_REQUEST.into_response();
        }
    };

    let span = tracing::Span::current();
    match request.call {
        Some(Call::PreReceive(call)) => {
            span.record(trogon_semconv::attribute::EVENT_TYPE, HookKind::PreReceive.as_str());
            let (repo, commands) = match validate(&call.repo, &call.commands) {
                Ok(valid) => valid,
                Err(err) => {
                    warn!(error = %err, "Invalid pre_receive hook");
                    return StatusCode::BAD_REQUEST.into_response();
                }
            };
            if let Err(status) = publish_commands(
                &state,
                signature,
                HookKind::PreReceive,
                repo,
                &call.actor,
                &commands,
                &call.push_options,
            )
            .await
            {
                return status.into_response();
            }
            // The gateway is an ingress, not a policy engine. Every command needs a judgement of
            // its own or Enroute fails the whole push, so every command is allowed.
            let judgements = call
                .commands
                .iter()
                .map(|command| RefJudgement {
                    refname: command.refname.clone(),
                    judgement: Judgement::Allow as i32,
                    reason: String::new(),
                })
                .collect();
            protobuf_response(Answer::PreReceive(PreReceiveResponse { judgements }))
        }
        Some(Call::PostReceive(call)) => {
            span.record(trogon_semconv::attribute::EVENT_TYPE, HookKind::PostReceive.as_str());
            let (repo, commands) = match validate(&call.repo, &call.commands) {
                Ok(valid) => valid,
                Err(err) => {
                    warn!(error = %err, "Invalid post_receive hook");
                    return StatusCode::BAD_REQUEST.into_response();
                }
            };
            if let Err(status) = publish_commands(
                &state,
                signature,
                HookKind::PostReceive,
                repo,
                &call.actor,
                &commands,
                &call.push_options,
            )
            .await
            {
                return status.into_response();
            }
            protobuf_response(Answer::PostReceive(PostReceiveResponse::default()))
        }
        Some(Call::Authorize(_)) => unsupported("authorize"),
        Some(Call::VisibleRefs(_)) => unsupported("visible_refs"),
        None => {
            warn!("Enroute hook request carries no call");
            StatusCode::BAD_REQUEST.into_response()
        }
    }
}

/// `authorize` and `visible_refs` need an answer the gateway cannot give without a policy. Any
/// non-200 fails the Git request, which is the safe direction.
fn unsupported(call: &'static str) -> Response {
    warn!(
        call,
        "Enroute called a hook the gateway does not serve; enable only pre_receive and post_receive in hooks.enabled"
    );
    StatusCode::NOT_IMPLEMENTED.into_response()
}

/// Publishes one JetStream message per command, in order, waiting for each ack. The first failure
/// stops the push: the caller answers non-200. A client retry is a new signed delivery, so
/// commands that were already stored are stored again and consumers must be idempotent.
async fn publish_commands<P: JetStreamPublisher, S: ObjectStorePut, C: EpochClock>(
    state: &AppState<P, S, C>,
    signature: &str,
    kind: HookKind,
    repo: &str,
    actor: &str,
    commands: &[ValidCommand<'_>],
    push_options: &[String],
) -> Result<(), StatusCode> {
    let subject = format!("{}.{}", state.subject_prefix, kind.subject_suffix());
    for valid in commands {
        let event = RefEvent {
            call: kind.as_str(),
            repo,
            actor,
            refname: &valid.command.refname,
            change: valid.change.as_str(),
            old_object_id: valid.old,
            new_object_id: valid.new,
            force: valid.command.force,
            push_options,
        };
        let payload = serde_json::to_vec(&event).map_err(|err| {
            warn!(error = %err, "Failed to serialize Enroute ref event");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

        let mut nats_headers = async_nats::HeaderMap::new();
        nats_headers.insert(NATS_HEADER_CALL, kind.as_str());
        if let Some(repo) = header_safe(repo) {
            nats_headers.insert(NATS_HEADER_REPO, repo);
        }
        nats_headers.insert(
            async_nats::header::NATS_MESSAGE_ID,
            dedup_id(signature, kind, repo, &valid.command.refname, valid.old, valid.new),
        );

        let outcome = state
            .publisher
            .publish_event(
                subject.clone(),
                nats_headers,
                Bytes::from(payload),
                state.nats_ack_timeout.into(),
            )
            .await;
        outcome_to_status(outcome)?;
    }
    info!(
        call = kind.as_str(),
        commands = commands.len(),
        "Published Enroute ref events to NATS"
    );
    Ok(())
}

#[cfg(test)]
mod tests;
