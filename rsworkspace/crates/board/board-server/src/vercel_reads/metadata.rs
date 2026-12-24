use axum::{
    Json,
    body::Bytes,
    extract::{
        Path, State,
        rejection::{BytesRejection, PathRejection},
    },
};
use board_domain::thread::{Labels, ThreadAction, ThreadError};
use board_runtime::access::Caller;
use http::{HeaderMap, StatusCode};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};

use super::{
    ReadError, Reads,
    identity::refresh_message_authors,
    load_block_reader, lookup_error, message_view,
    scope::{Scope, channel_of},
    writes::{
        FORBIDDEN, INVALID, authenticate_write, canonical_client_id, optional_labels, parse_body, present, resolve,
        valid_label_key, validates_labels,
    },
};

use crate::vercel_reads::constants::METADATA_POST_MISSING as POST_MISSING;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReactBody {
    emoji: String,
    #[serde(default)]
    remove: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LabelBody {
    #[serde(default, deserialize_with = "optional_labels")]
    set: Option<Labels>,
    #[serde(default, deserialize_with = "present")]
    unset: Option<Vec<String>>,
    #[serde(default, rename = "if")]
    expected: BTreeMap<String, Option<String>>,
}

pub(super) async fn posted(
    State(reads): State<Arc<Reads>>,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_write(&reads, headers).await?;
    let Path(id) = path.map_err(|_| INVALID)?;
    if id.is_empty() || id.encode_utf16().count() > 200 || id.contains('\0') {
        return Err(INVALID);
    }
    let id = if id.starts_with("key:") {
        canonical_client_id(id, &reads, &caller).map_err(|_| POST_MISSING)?
    } else {
        id
    };
    let (history, message_id) = reads
        .gateway
        .store
        .read_vercel_post(&reads.board, &caller, &id)
        .await
        .map_err(|error| match lookup_error(error).0 {
            StatusCode::NOT_FOUND => POST_MISSING,
            _ => ReadError::UNAVAILABLE,
        })?
        .ok_or(POST_MISSING)?;
    if let Some(scope) = &scope {
        scope
            .for_read(&caller, &channel_of(&history.state)?)
            .map_err(|_| POST_MISSING)?;
    }
    let root = history.state.thread_id.as_deref().ok_or(ReadError::UNAVAILABLE)?;
    let message = history.state.message(&message_id).ok_or(POST_MISSING)?;
    let mut blocks = None;
    load_block_reader(&reads, &mut blocks, [message]).await?;
    let mut view = message_view(&reads, &history, root, message, blocks.as_ref());
    Box::pin(refresh_message_authors(&reads, &caller, scope.as_ref(), [&mut view])).await?;
    Ok(Json(crate::vercel_reads::wire::encode(
        crate::vercel_reads::wire::MessageResponse { message: view },
    )?))
}

pub(super) async fn react(
    State(reads): State<Arc<Reads>>,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_write(&reads, headers).await?;
    let Path(id) = path.map_err(|_| INVALID)?;
    let input: ReactBody = parse_body(&body.map_err(|_| INVALID)?)?;
    let name = input.emoji.as_str();
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'+' | b'-'))
        || matches!(name, "__proto__" | "constructor" | "prototype")
    {
        return Err(INVALID);
    }
    let action = ThreadAction::React {
        message: id.clone(),
        emoji: input.emoji.try_into().map_err(|_| INVALID)?,
        remove: input.remove,
    };
    Box::pin(change(&reads, &caller, scope.as_ref(), &id, action)).await
}

pub(super) async fn label(
    State(reads): State<Arc<Reads>>,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_write(&reads, headers).await?;
    let Path(id) = path.map_err(|_| INVALID)?;
    let input: LabelBody = parse_body(&body.map_err(|_| INVALID)?)?;
    if input.set.is_none() && input.unset.is_none() || input.expected.len() > 16 {
        return Err(INVALID);
    }
    let set = input.set.unwrap_or_default();
    let unset = input.unset.unwrap_or_default();
    if !validates_labels(&set)
        || !unset.iter().all(|key| valid_label_key(key))
        || input.expected.iter().any(|(key, value)| {
            !valid_label_key(key)
                || value
                    .as_ref()
                    .is_some_and(|value| value.encode_utf16().count() > 256 || value.contains('\0'))
        })
    {
        return Err(INVALID);
    }
    let mut changes: BTreeMap<_, _> = set.into_iter().map(|(key, value)| (key, Some(value))).collect();
    changes.extend(unset.into_iter().map(|key| (key, None)));
    let action = ThreadAction::VercelLabels {
        id: id.clone(),
        changes,
        expected: input.expected,
    };
    Box::pin(change(&reads, &caller, scope.as_ref(), &id, action)).await
}

async fn change(
    reads: &Reads,
    caller: &Caller,
    scope: Option<&Scope>,
    id: &str,
    action: ThreadAction,
) -> Result<Json<Value>, ReadError> {
    let store = &reads.gateway.store;
    for _ in 0..8 {
        let (thread, history) = Box::pin(resolve(reads, caller, id)).await?;
        let limited = scope
            .map(|scope| scope.for_read(caller, &channel_of(&history.state)?))
            .transpose()?;
        let writer = limited.as_ref().unwrap_or(caller);
        match Box::pin(store.write_vercel_message(&reads.board, writer, &thread, None, action.clone())).await {
            Ok(_) => {
                return Ok(Json(crate::vercel_reads::wire::encode(
                    crate::vercel_reads::wire::OkResponse { ok: true },
                )?));
            }
            Err(error) => match error.chain().find_map(|cause| cause.downcast_ref::<ThreadError>()) {
                Some(ThreadError::NoChange) => {
                    return Ok(Json(crate::vercel_reads::wire::encode(
                        crate::vercel_reads::wire::OkResponse { ok: true },
                    )?));
                }
                Some(ThreadError::RevisionConflict) => continue,
                Some(ThreadError::LabelConflict(_)) => {
                    return Err(ReadError(
                        StatusCode::CONFLICT,
                        "label_conflict",
                        "labels differ from the requested condition",
                    ));
                }
                Some(ThreadError::Deleted) => {
                    return Err(ReadError(
                        StatusCode::BAD_REQUEST,
                        "message_deleted",
                        "message was deleted",
                    ));
                }
                _ => {
                    return Err(match crate::rpc::service_error(error).code {
                        connectrpc::ErrorCode::PermissionDenied => FORBIDDEN,
                        connectrpc::ErrorCode::NotFound => ReadError::MISSING,
                        connectrpc::ErrorCode::InvalidArgument => INVALID,
                        _ => ReadError::UNAVAILABLE,
                    });
                }
            },
        }
    }
    Err(ReadError::UNAVAILABLE)
}
