mod constants;
mod event;

use std::sync::Arc;

use axum::{
    Json,
    extract::{
        Path, Query, State,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
};
use board_domain::board::{ConnectorSyncGrant, Principal};
use board_runtime::{
    access::Caller,
    pull_watchers::{InboxAck, InboxDisposition, InboxError, InboxEvent, InboxMatch, InboxPushInput, PullWatcherError},
};
use chrono::{DateTime, SecondsFormat};
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ReadError, Reads, authenticate_scoped, validation::present, watchers, wire};
use constants::{FORBIDDEN, MISSING};

#[derive(Deserialize)]
pub(super) struct PushRequest {
    events: Vec<PushEventWire>,
}

#[derive(Deserialize)]
struct PushEventWire {
    id: String,
    event: Value,
    #[serde(default)]
    raw: Value,
}

#[derive(Deserialize)]
pub(super) struct NextQuery {
    limit: Option<usize>,
}

#[derive(Deserialize)]
pub(super) struct HistoryQuery {
    channel: Option<String>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
pub(super) struct AckRequest {
    lease: String,
    #[serde(default, deserialize_with = "present")]
    error: Option<String>,
}

#[derive(Serialize)]
struct InboxItemResponse {
    id: String,
    key: String,
    thread: String,
    lease: String,
    attempt: u8,
    event: Value,
    raw: Value,
}

#[derive(Serialize)]
struct InboxNextResponse {
    items: Vec<InboxItemResponse>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InboxEntryResponse {
    id: String,
    channel: String,
    created_at: String,
    sync: String,
    event: Value,
    raw: Value,
}

#[derive(Serialize)]
struct InboxHistoryResponse {
    events: Vec<InboxEntryResponse>,
}

async fn own(reads: &Reads, headers: HeaderMap, key: &str) -> Result<Caller, ReadError> {
    let (caller, scope) = authenticate_scoped(reads, headers).await?;
    if scope.is_some()
        || caller.access.delegated_cap.is_some()
        || caller.profile.is_some()
        || !matches!(caller.access.principal, Principal::Workload(_))
    {
        return Err(FORBIDDEN);
    }
    if !ConnectorSyncGrant::valid_key(key) {
        return Err(ReadError::INVALID_QUERY);
    }
    let store = &reads.gateway.store;
    let queue = store.pull_watchers().await.map_err(queue_error)?;
    let snapshot = queue
        .snapshot(&reads.board, &caller.access.principal)
        .await
        .map_err(queue_error)?;
    if !snapshot.registration().is_some_and(|registration| {
        registration
            .sync()
            .iter()
            .any(|entry| entry.key == key && entry.platform == "slack")
    }) {
        return Err(FORBIDDEN);
    }
    let state = store.board_state(&reads.board).await.map_err(queue_error)?;
    if !state
        .channels()
        .iter()
        .any(|channel| caller.can_sync(&state, channel, key))
    {
        return Err(FORBIDDEN);
    }
    Ok(caller)
}

async fn linked(reads: &Reads, caller: &Caller, key: &str, channel: &str, thread: &str) -> Result<(), ReadError> {
    let store = &reads.gateway.store;
    let Some((native_thread, _)) = store
        .find_slack_root(&reads.board, caller, thread, None)
        .await
        .map_err(queue_error)?
    else {
        return Err(FORBIDDEN);
    };
    let state = store
        .thread_state(&reads.board, &native_thread)
        .await
        .map_err(queue_error)?;
    if !state
        .root()
        .and_then(|root| root.slack_origin.as_ref())
        .is_some_and(|origin| origin.key == key && origin.origin.channel == channel && origin.origin.thread == thread)
    {
        return Err(FORBIDDEN);
    }
    Ok(())
}

async fn readable(reads: &Reads, caller: &Caller, key: &str, event: &InboxEvent) -> Result<bool, ReadError> {
    match linked(reads, caller, key, &event.channel, &event.thread).await {
        Ok(()) => Ok(true),
        Err(ReadError(StatusCode::FORBIDDEN, _, _)) => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) async fn push(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    body: Result<Json<PushRequest>, JsonRejection>,
) -> Result<Json<Value>, ReadError> {
    let Path(key) = path.map_err(|_| ReadError::INVALID_QUERY)?;
    let caller = own(&reads, headers, &key).await?;
    let Json(body) = body.map_err(|_| ReadError::INVALID_QUERY)?;
    if !(1..=50).contains(&body.events.len()) {
        return Err(ReadError::INVALID_QUERY);
    }
    let events = body
        .events
        .into_iter()
        .map(|input| {
            if !event::bounded(&input.id, 1, 300) {
                return Err(ReadError::INVALID_QUERY);
            }
            let (channel, thread) = event::location(&input.event, &key)?;
            Ok(InboxPushInput {
                platform_id: input.id,
                channel,
                thread,
                event: input.event,
                raw_json: Some(serde_json::to_string(&input.raw).map_err(|_| ReadError::INVALID_QUERY)?),
            })
        })
        .collect::<Result<Vec<_>, ReadError>>()?;
    for event in &events {
        linked(&reads, &caller, &key, &event.channel, &event.thread).await?;
    }
    reads
        .gateway
        .store
        .pull_watchers()
        .await
        .map_err(queue_error)?
        .push_inbox(
            &reads.board,
            &caller.access.principal,
            &key,
            events,
            watchers::milliseconds()?,
        )
        .await
        .map_err(queue_error)?;
    Ok(Json(wire::encode(wire::OkResponse { ok: true })?))
}

pub(super) async fn next(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<NextQuery>, QueryRejection>,
) -> Result<Json<Value>, ReadError> {
    let Path(key) = path.map_err(|_| ReadError::INVALID_QUERY)?;
    let caller = own(&reads, headers, &key).await?;
    let Query(query) = query.map_err(|_| ReadError::INVALID_QUERY)?;
    let limit = query.limit.unwrap_or(10);
    if !(1..=50).contains(&limit) {
        return Err(ReadError::INVALID_QUERY);
    }
    let queue = reads.gateway.store.pull_watchers().await.map_err(queue_error)?;
    let snapshot = queue
        .snapshot(&reads.board, &caller.access.principal)
        .await
        .map_err(queue_error)?;
    let now = watchers::milliseconds()?;
    let mut visible = Vec::new();
    for event in snapshot.inbox_claimable(&key, now) {
        if readable(&reads, &caller, &key, &event).await? {
            visible.push(event.id);
        }
    }
    let matches = queue
        .pull_inbox_visible(&reads.board, &caller.access.principal, &key, limit, now, &visible)
        .await
        .map_err(queue_error)?;
    let items = matches.into_iter().map(item_view).collect::<Result<Vec<_>, _>>()?;
    Ok(Json(wire::encode(InboxNextResponse { items })?))
}

pub(super) async fn ack(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    path: Result<Path<(String, String)>, PathRejection>,
    body: Result<Json<AckRequest>, JsonRejection>,
) -> Result<Json<Value>, ReadError> {
    let Path((key, id)) = path.map_err(|_| ReadError::INVALID_QUERY)?;
    let caller = own(&reads, headers, &key).await?;
    let Json(body) = body.map_err(|_| ReadError::INVALID_QUERY)?;
    if !event::bounded(&id, 1, 128)
        || !event::bounded(&body.lease, 1, 64)
        || body
            .error
            .as_deref()
            .is_some_and(|error| !event::bounded(error, 1, 500))
    {
        return Err(ReadError::INVALID_QUERY);
    }
    let queue = reads.gateway.store.pull_watchers().await.map_err(queue_error)?;
    let snapshot = queue
        .snapshot(&reads.board, &caller.access.principal)
        .await
        .map_err(queue_error)?;
    let event = snapshot.inbox_event(&key, &id).ok_or(MISSING)?;
    linked(&reads, &caller, &key, &event.channel, &event.thread).await?;
    let disposition = if body.error.is_some() {
        InboxDisposition::Retry
    } else {
        InboxDisposition::Complete
    };
    queue
        .ack_inbox(
            &reads.board,
            &caller.access.principal,
            &key,
            InboxAck {
                id: &id,
                lease: &body.lease,
                disposition,
            },
            watchers::milliseconds()?,
        )
        .await
        .map_err(queue_error)?;
    Ok(Json(wire::encode(wire::OkResponse { ok: true })?))
}

pub(super) async fn history(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    query: Result<Query<HistoryQuery>, QueryRejection>,
) -> Result<Json<Value>, ReadError> {
    let Path(key) = path.map_err(|_| ReadError::INVALID_QUERY)?;
    let caller = own(&reads, headers, &key).await?;
    let Query(query) = query.map_err(|_| ReadError::INVALID_QUERY)?;
    let limit = query.limit.unwrap_or(50);
    if !(1..=500).contains(&limit) {
        return Err(ReadError::INVALID_QUERY);
    }
    let queue = reads.gateway.store.pull_watchers().await.map_err(queue_error)?;
    let snapshot = queue
        .snapshot(&reads.board, &caller.access.principal)
        .await
        .map_err(queue_error)?;
    let mut events = Vec::new();
    for event in snapshot
        .inbox_history(&key, query.channel.as_deref())
        .map_err(queue_error)?
    {
        if readable(&reads, &caller, &key, event).await? {
            events.push(entry_view(event.clone())?);
            if events.len() >= limit {
                break;
            }
        }
    }
    Ok(Json(wire::encode(InboxHistoryResponse { events })?))
}

fn raw(event: &InboxEvent) -> Result<Value, ReadError> {
    event
        .raw_json
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map(|raw| raw.unwrap_or(Value::Null))
        .map_err(|_| ReadError::UNAVAILABLE)
}

fn item_view(item: InboxMatch) -> Result<InboxItemResponse, ReadError> {
    let raw = raw(&item.event)?;
    Ok(InboxItemResponse {
        id: item.event.id,
        key: item.event.key,
        thread: item.event.thread,
        lease: item.lease,
        attempt: item.attempt,
        event: item.event.event,
        raw,
    })
}

fn entry_view(event: InboxEvent) -> Result<InboxEntryResponse, ReadError> {
    let raw = raw(&event)?;
    let time = i64::try_from(event.received_at_ms).map_err(|_| ReadError::UNAVAILABLE)?;
    let created = DateTime::from_timestamp_millis(time).ok_or(ReadError::UNAVAILABLE)?;
    Ok(InboxEntryResponse {
        id: event.id,
        channel: event.channel,
        created_at: created.to_rfc3339_opts(SecondsFormat::Millis, true),
        sync: event.key,
        event: event.event,
        raw,
    })
}

fn queue_error(error: anyhow::Error) -> ReadError {
    if let Some(error) = error.downcast_ref::<InboxError>() {
        return match error {
            InboxError::Entropy(_) => ReadError::UNAVAILABLE,
            _ => ReadError::INVALID_QUERY,
        };
    }
    match error.downcast_ref::<PullWatcherError>() {
        Some(PullWatcherError::NoRegistration) => FORBIDDEN,
        Some(PullWatcherError::NoMatch) => MISSING,
        Some(PullWatcherError::StaleLease) => ReadError(
            StatusCode::CONFLICT,
            "stale_lease",
            "that inbox lease ran out or has been replaced",
        ),
        _ => ReadError::UNAVAILABLE,
    }
}
