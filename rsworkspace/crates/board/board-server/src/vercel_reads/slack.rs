use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{
        Query, State,
        rejection::{BytesRejection, QueryRejection},
    },
};
use board_domain::thread::{ActorProfile, SlackImportOrigin, ThreadError};
use board_runtime::{
    access::{Caller, SlackRootImport, SlackTextEdit},
    pull_watchers::InboxLease,
    slack_inbound::{SlackInboundError, SlackReply},
};
use http::{HeaderMap, StatusCode};
use serde::Deserialize;
use serde_json::Value;

pub(super) use super::slack_input::timestamp;
use super::{
    ReadError, Reads, authenticate_scoped,
    slack_input::{EditBody, ImportBody, ImportRequest, Source, bounded_text, external_thread},
    writes,
};

use crate::vercel_reads::constants::{
    SLACK_FORBIDDEN as FORBIDDEN, SLACK_INVALID as INVALID, SLACK_QUEUE_FULL as QUEUE_FULL,
    SLACK_UNSUPPORTED as UNSUPPORTED,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FindQuery {
    post: Option<String>,
    thread: Option<String>,
    message: Option<String>,
}

pub(super) async fn connector(reads: &Reads, headers: HeaderMap) -> Result<Caller, ReadError> {
    let (caller, scope) = authenticate_scoped(reads, headers).await?;
    if scope.is_some() {
        return Err(FORBIDDEN);
    }
    Ok(caller)
}

pub(super) async fn import(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<Value>, ReadError> {
    let proof = inbox_proof::parse(&headers)?;
    let caller = connector(&reads, headers.clone()).await?;
    let body = body.map_err(|_| INVALID)?;
    let value = serde_json::from_slice(&body).map_err(|_| INVALID)?;
    if let Some(key) = super::connector_records::dispatch_key(&reads, &caller, &value).await? {
        return super::connector_records::import(&reads, &caller, &key, &body, proof).await;
    }
    match serde_json::from_slice(&body).map_err(|_| INVALID)? {
        ImportRequest::Post(input) => Box::pin(post(&reads, &caller, input, proof)).await,
        ImportRequest::Edit(input) => Box::pin(edit(&reads, &caller, input, proof)).await,
        ImportRequest::Unsupported => Err(UNSUPPORTED),
    }
}

pub(super) async fn enqueue(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<StatusCode, ReadError> {
    let caller = connector(&reads, headers).await?;
    let input = serde_json::from_slice(&body.map_err(|_| INVALID)?).map_err(|_| INVALID)?;
    let ImportRequest::Post(input) = input else {
        return Err(UNSUPPORTED);
    };
    if input.channel.is_some() || !input.labels.is_empty() {
        return Err(INVALID);
    }
    let origin = import_origin(&input, None)?.ok_or(INVALID)?;
    let thread = input.re.ok_or(INVALID)?;
    reads
        .gateway
        .store
        .enqueue_slack_reply(
            &reads.board,
            &caller,
            SlackReply {
                thread,
                key: input.from,
                origin,
                author: input.author.id,
                display: ActorProfile {
                    name: input.author.name,
                    avatar: input.author.avatar,
                    workflow_repository: None,
                    workflow_repository_id: None,
                },
                content: writes::parse_content(input.text, false)?,
            },
        )
        .await
        .map_err(|error| {
            if error
                .downcast_ref::<SlackInboundError>()
                .is_some_and(|kind| matches!(kind, SlackInboundError::Full))
            {
                return QUEUE_FULL;
            }
            import_error(error)
        })?;
    Ok(StatusCode::ACCEPTED)
}

fn import_origin(input: &ImportBody, root_inbox: Option<&str>) -> Result<Option<SlackImportOrigin>, ReadError> {
    if input.source.key != input.from
        || external_thread(&input.source.thread) != Some((input.from.as_str(), input.source.channel.as_str()))
        || !input.author.valid_for(&input.from)
        || !bounded_text(&input.id, 200)
    {
        return Err(INVALID);
    }
    input
        .origin
        .as_ref()
        .map(|origin| {
            if origin.channel != input.source.channel
                || origin.thread != input.source.thread
                || (!timestamp(&origin.message)
                    && !root_inbox.is_some_and(|id| origin.message.strip_prefix("root:") == Some(id)))
                || origin.subthread.is_some()
                || origin.context.is_some()
            {
                return Err(INVALID);
            }
            Ok(SlackImportOrigin {
                channel: origin.channel.clone(),
                thread: origin.thread.clone(),
                message: origin.message.clone(),
            })
        })
        .transpose()
}

async fn post(
    reads: &Reads,
    caller: &Caller,
    input: ImportBody,
    proof: Option<InboxLease<'_>>,
) -> Result<Json<Value>, ReadError> {
    let store = &reads.gateway.store;
    let admission = match proof.as_ref() {
        Some(proof) => Some(inbox_proof::authorize(reads, caller, proof, &input.from, &input.source).await?),
        None => None,
    };
    let channel = match (input.channel.as_ref(), admission.as_ref()) {
        (Some(channel), Some(admission)) if channel != admission.channel() => return Err(FORBIDDEN),
        (_, Some(admission)) => admission.channel().clone(),
        (Some(channel), None) => channel.clone(),
        (None, None) => {
            let thread = input.re.as_deref().ok_or(INVALID)?;
            store
                .slack_reply_channel(&reads.board, caller, thread, &input.from, &input.source.thread)
                .await
                .map_err(import_error)?
        }
    };
    let state = store
        .board_state(&reads.board)
        .await
        .map_err(|_| ReadError::UNAVAILABLE)?;
    if !caller.can_sync(&state, &channel, &input.from) {
        return Err(FORBIDDEN);
    }
    if !input.labels.is_empty() {
        return Err(UNSUPPORTED);
    }
    let root_inbox = match input.re.as_ref() {
        None => proof.as_ref().map(|proof| proof.id),
        Some(_) => None,
    };
    let origin = import_origin(&input, root_inbox)?;
    let request = SlackRootImport {
        channel: &channel,
        key: &input.from,
        id: &input.id,
        external_thread: &input.source.thread,
        actor_profile: &input.author.id,
        display: ActorProfile {
            name: input.author.name,
            avatar: input.author.avatar,
            workflow_repository: None,
            workflow_repository_id: None,
        },
        content: writes::parse_content(input.text, false)?,
        origin,
        no_sync: input.no_sync,
    };
    if let Some(proof) = proof.as_ref() {
        inbox_proof::verify(reads, caller, proof, &input.from, &input.source).await?;
    }
    let receipt = match input.re {
        Some(thread) => store.import_slack_reply(&reads.board, caller, &thread, request).await,
        None => match admission.as_ref() {
            Some(admission) => {
                store
                    .import_admitted_slack_root(&reads.board, caller, admission, request)
                    .await
            }
            None => store.import_slack_root(&reads.board, caller, request).await,
        },
    }
    .map_err(import_error)?;
    Ok(Json(crate::vercel_reads::wire::encode(
        crate::vercel_reads::wire::MessageResponse {
            message: receipt.message_id,
        },
    )?))
}

async fn edit(
    reads: &Reads,
    caller: &Caller,
    input: EditBody,
    proof: Option<InboxLease<'_>>,
) -> Result<Json<Value>, ReadError> {
    let (key, channel) = external_thread(&input.origin.thread).ok_or(INVALID)?;
    if let Some(proof) = proof.as_ref() {
        inbox_proof::authorize(
            reads,
            caller,
            proof,
            &input.from,
            &Source {
                key: key.into(),
                channel: channel.into(),
                thread: input.origin.thread.clone(),
            },
        )
        .await?;
    }
    if input.from != key
        || !input.author.valid_for(key)
        || !timestamp(&input.origin.message)
        || input.source.as_ref().is_some_and(|source| {
            source.key != key || source.channel != channel || source.thread != input.origin.thread
        })
    {
        return Err(INVALID);
    }
    let message = reads
        .gateway
        .store
        .edit_slack_text(
            &reads.board,
            caller,
            SlackTextEdit {
                key,
                external_thread: &input.origin.thread,
                external_message: &input.origin.message,
                actor_profile: &input.author.id,
                content: writes::parse_content(input.text, false)?,
            },
        )
        .await
        .map_err(import_error)?;
    Ok(Json(crate::vercel_reads::wire::encode(
        crate::vercel_reads::wire::MessageResponse { message },
    )?))
}

pub(super) async fn find(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    query: Result<Query<FindQuery>, QueryRejection>,
) -> Result<Json<Value>, ReadError> {
    let caller = connector(&reads, headers).await?;
    let Query(query) = query.map_err(|_| ReadError::INVALID_QUERY)?;
    let store = &reads.gateway.store;
    if let Some(post) = query.post {
        if query.thread.is_some() || query.message.is_some() || !bounded_text(&post, 200) {
            return Err(ReadError::INVALID_QUERY);
        }
        let found = store
            .find_connector_post(&reads.board, &caller, &post)
            .await
            .map_err(super::connector_records::import_error)?;
        let (thread, message) = found.map_or((None, None), |(thread, message)| (Some(thread), Some(message)));
        return Ok(Json(super::wire::encode(super::wire::FindMessageResponse {
            thread,
            message,
        })?));
    }
    let thread = query.thread.ok_or(ReadError::INVALID_QUERY)?;
    if !(3..=300).contains(&thread.encode_utf16().count())
        || thread.contains('\0')
        || query
            .message
            .as_deref()
            .is_some_and(|id| id.is_empty() || id.encode_utf16().count() > 300 || id.contains('\0'))
    {
        return Err(ReadError::INVALID_QUERY);
    }
    if let Some((key, _)) = external_thread(&thread) {
        let queue = store.pull_watchers().await.map_err(|_| ReadError::UNAVAILABLE)?;
        let snapshot = queue
            .snapshot(&reads.board, &caller.access.principal)
            .await
            .map_err(|_| ReadError::UNAVAILABLE)?;
        if !snapshot
            .registration()
            .is_some_and(|registration| registration.sync().iter().any(|entry| entry.key == key))
        {
            return legacy_find(&reads, &caller, &thread, query.message.as_deref()).await;
        }
    }
    let generic = store
        .find_connector_root(&reads.board, &caller, &thread, query.message.as_deref())
        .await
        .map_err(super::connector_records::import_error)?;
    if generic.is_some() || external_thread(&thread).is_none() {
        let (thread, message) = generic.map_or((None, None), |(thread, message)| {
            (Some(thread), query.message.as_ref().map(|_| message))
        });
        return Ok(Json(super::wire::encode(super::wire::FindMessageResponse {
            thread,
            message,
        })?));
    }
    legacy_find(&reads, &caller, &thread, query.message.as_deref()).await
}

async fn legacy_find(
    reads: &Reads,
    caller: &Caller,
    thread: &str,
    message: Option<&str>,
) -> Result<Json<Value>, ReadError> {
    if message.is_some_and(|id| !timestamp(id)) {
        return Err(ReadError::INVALID_QUERY);
    }
    let found = reads
        .gateway
        .store
        .find_slack_root(&reads.board, caller, thread, message)
        .await
        .map_err(import_error)?;
    let (thread, message) = found.map_or((None, None), |(thread, found)| (Some(thread), message.map(|_| found)));
    Ok(Json(super::wire::encode(super::wire::FindMessageResponse {
        thread,
        message,
    })?))
}

fn import_error(error: anyhow::Error) -> ReadError {
    if matches!(error.downcast_ref(), Some(ThreadError::RevisionConflict)) {
        return ReadError(
            StatusCode::CONFLICT,
            "revision_conflict",
            "the message changed before the Slack edit could be applied",
        );
    }
    if error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<ThreadError>(),
            Some(ThreadError::ThreadExists | ThreadError::MessageExists)
        )
    }) {
        return ReadError(
            StatusCode::CONFLICT,
            "already_synced",
            "the Slack source already has a Board message",
        );
    }
    writes::write_error(error)
}
mod inbox_proof;
