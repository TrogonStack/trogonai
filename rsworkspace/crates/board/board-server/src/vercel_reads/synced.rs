use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State, rejection::PathRejection},
};
use board_runtime::access::AccessError;
use http::HeaderMap;
use serde::Serialize;
use serde_json::Value;

use super::{ReadError, Reads, authenticate_scoped, lookup_error, scope, wire};

#[derive(Serialize)]
struct SyncedResponse {
    targets: Vec<SyncedTarget>,
}

#[derive(Serialize)]
struct SyncedTarget {
    target: String,
    key: String,
    thread: Option<String>,
    message: Option<String>,
    url: Option<String>,
    undelivered: Option<String>,
}

pub(super) async fn synced(
    State(reads): State<Arc<Reads>>,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_scoped(&reads, headers).await?;
    let Path(id) = path.map_err(|_| ReadError::INVALID_QUERY)?;
    if id.is_empty() || id.len() > 128 {
        return Err(ReadError::INVALID_QUERY);
    }
    let store = &reads.gateway.store;
    let root = Box::pin(store.resolve_thread_id(&reads.board, &caller.access, &id))
        .await
        .map_err(lookup_error)?;
    let state = store
        .read_thread(&reads.board, &caller, &root)
        .await
        .map_err(lookup_error)?;
    let channel = scope::channel_of(&state)?;
    let reader = match &scope {
        Some(scope) => scope.for_read(&caller, &channel)?,
        None => caller.clone(),
    };
    let state = store
        .read_thread(&reads.board, &reader, &root)
        .await
        .map_err(lookup_error)?;
    if state.channel.as_deref() != Some(channel.as_str()) || state.message(&id).is_none() {
        return Err(ReadError::MISSING);
    }

    let snapshot = match store.connector_retained_delivery(&reads.board, &caller, &id).await {
        Ok(snapshot) => snapshot,
        Err(error)
            if error
                .chain()
                .any(|cause| matches!(cause.downcast_ref::<AccessError>(), Some(AccessError::Denied))) =>
        {
            return Ok(Json(wire::encode(SyncedResponse { targets: Vec::new() })?));
        }
        Err(error) => return Err(lookup_error(error)),
    };
    let targets = snapshot
        .link
        .targets
        .iter()
        .map(|target| {
            let key = target
                .split_once(':')
                .map_or(target.as_str(), |(key, _)| key)
                .to_owned();
            let external = snapshot.link.external.get(target).cloned();
            let copy = snapshot
                .copies
                .get(target)
                .or_else(|| external.as_ref().and_then(|thread| snapshot.copies.get(thread)));
            SyncedTarget {
                target: target.clone(),
                key,
                thread: copy.map(|copy| copy.thread.clone()).or_else(|| external.clone()),
                message: copy.map(|copy| copy.message.clone()),
                url: None,
                undelivered: snapshot.undelivered.get(target).cloned(),
            }
        })
        .collect();
    Ok(Json(wire::encode(SyncedResponse { targets })?))
}
