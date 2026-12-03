mod changes;
mod input;

use std::collections::BTreeMap;

use axum::Json;
use board_domain::{board::ConnectorSyncGrant, thread::ThreadError};
use board_runtime::{
    access::Caller, connector_admission::ConnectorIntake, connector_import::ConnectorPostInput,
    pull_watchers::InboxLease,
};
use http::StatusCode;
use serde_json::Value;

use super::{ReadError, Reads, writes};
use input::ImportInput;

const INVALID: ReadError = ReadError(StatusCode::BAD_REQUEST, "invalid_request", "invalid connector import");
const FORBIDDEN: ReadError = ReadError(StatusCode::FORBIDDEN, "forbidden", "connector access is required");
const UNSUPPORTED: ReadError = ReadError(
    StatusCode::NOT_IMPLEMENTED,
    "not_supported",
    "unsupported connector import",
);

fn input_key(body: &Value) -> Option<&str> {
    body.get("from").and_then(Value::as_str).or_else(|| {
        body.get("author")?
            .get("id")?
            .as_str()?
            .split_once(':')
            .map(|(key, _)| key)
    })
}

pub(super) async fn dispatch_key(reads: &Reads, caller: &Caller, body: &Value) -> Result<Option<String>, ReadError> {
    let Some(key) = input_key(body).filter(|key| ConnectorSyncGrant::valid_key(key)) else {
        return Ok(None);
    };
    let queue = reads
        .gateway
        .store
        .pull_watchers()
        .await
        .map_err(|_| ReadError::UNAVAILABLE)?;
    let snapshot = queue
        .snapshot(&reads.board, &caller.access.principal)
        .await
        .map_err(|_| ReadError::UNAVAILABLE)?;
    let registered = snapshot
        .registration()
        .and_then(|registration| registration.sync().iter().find(|entry| entry.key == key));
    let legacy_retry = if registered.is_some_and(|entry| entry.platform == "slack")
        && body.get("op").and_then(Value::as_str) == Some("post")
        && body.get("origin").is_none_or(Value::is_null)
        && let Some(id) = body.get("id").and_then(Value::as_str)
    {
        reads
            .gateway
            .store
            .find_legacy_connector_post(&reads.board, caller, key, id)
            .await
            .map_err(import_error)?
            .is_some()
    } else {
        false
    };
    Ok(match registered {
        Some(entry)
            if entry.platform != "slack"
                || body.get("from").is_some_and(Value::is_null)
                || matches!(
                    body.get("op").and_then(Value::as_str),
                    Some("delete" | "react" | "labels" | "links")
                )
                || !super::slack::legacy_shape(body)
                || (body.get("op").and_then(Value::as_str) == Some("post")
                    && body.get("origin").is_none_or(Value::is_null)
                    && !legacy_retry) =>
        {
            Some(key.into())
        }
        None if body.get("op").and_then(Value::as_str) == Some("post")
            && body.get("source").is_none()
            && !body
                .get("origin")
                .and_then(|origin| origin.get("thread"))
                .and_then(Value::as_str)
                .is_some_and(|thread| super::slack::external_thread(thread).is_some()) =>
        {
            Some(key.into())
        }
        _ => None,
    })
}

pub(super) async fn import(
    reads: &Reads,
    caller: &Caller,
    key: &str,
    body: &[u8],
    proof: Option<InboxLease<'_>>,
) -> Result<Json<Value>, ReadError> {
    if caller.profile.is_some() || caller.access.delegated_cap.is_some() {
        return Err(FORBIDDEN);
    }
    let store = &reads.gateway.store;
    let state = store
        .board_state(&reads.board)
        .await
        .map_err(|_| ReadError::UNAVAILABLE)?;
    let queue = store.pull_watchers().await.map_err(|_| ReadError::UNAVAILABLE)?;
    let registration = queue
        .snapshot(&reads.board, &caller.access.principal)
        .await
        .map_err(|_| ReadError::UNAVAILABLE)?;
    if !registration
        .registration()
        .is_some_and(|registration| registration.sync().iter().any(|entry| entry.key == key))
        || !state
            .channels()
            .iter()
            .any(|channel| caller.can_sync(&state, channel, key))
    {
        return Err(FORBIDDEN);
    }
    let intake = match proof {
        Some(proof) => Some(
            store
                .admit_connector_intake(&reads.board, caller, key, proof)
                .await
                .map_err(import_error)?,
        ),
        None => None,
    };
    match serde_json::from_slice(body).map_err(|_| INVALID)? {
        ImportInput::Post(input) => Box::pin(post(reads, caller, key, *input, intake.as_ref())).await,
        ImportInput::Edit(input) => Box::pin(changes::edit(reads, caller, key, *input, intake.as_ref())).await,
        ImportInput::Delete(input) => Box::pin(changes::delete(reads, caller, key, *input, intake.as_ref())).await,
        ImportInput::React(input) => Box::pin(changes::react(reads, caller, key, *input, intake.as_ref())).await,
        ImportInput::Labels(input) => Box::pin(changes::labels(reads, caller, key, *input, intake.as_ref())).await,
        ImportInput::Links(input) => Box::pin(changes::links(reads, caller, key, *input, intake.as_ref())).await,
        ImportInput::Unsupported => Err(UNSUPPORTED),
    }
}

async fn post(
    reads: &Reads,
    caller: &Caller,
    key: &str,
    input: input::PostInput,
    intake: Option<&ConnectorIntake>,
) -> Result<Json<Value>, ReadError> {
    if input.mentioned.len() > 50
        || input.links.len() > 10
        || input.attachments.len() > 10
        || !writes::validates_labels(&input.labels)
    {
        return Err(INVALID);
    }
    let origin = input.origin.map(TryInto::try_into).transpose()?;
    if let Some(intake) = intake
        && input.source.as_ref().is_some_and(|source| {
            source.key != key || source.channel != intake.event().channel || source.thread != intake.event().thread
        })
    {
        return Err(FORBIDDEN);
    }
    if input.source.as_ref().is_some_and(|source| {
        source.key != key
            || !(3..=300).contains(&source.channel.encode_utf16().count())
            || !(3..=300).contains(&source.thread.encode_utf16().count())
            || origin
                .as_ref()
                .is_some_and(|origin: &board_domain::thread::ConnectorOrigin| {
                    origin.thread() != source.thread
                        || origin.channel().is_some_and(|channel| channel != source.channel)
                })
    }) {
        return Err(INVALID);
    }
    let store = &reads.gateway.store;
    let (thread, channel) = match input.re.as_deref() {
        Some(reference) => {
            let (thread, history) = writes::resolve(reads, caller, reference).await?;
            let channel = history
                .state
                .channel
                .as_deref()
                .ok_or(ReadError::UNAVAILABLE)?
                .parse()
                .map_err(|_| ReadError::UNAVAILABLE)?;
            if input.channel.as_ref().is_some_and(|requested| requested != &channel) {
                return Err(FORBIDDEN);
            }
            (Some(thread), channel)
        }
        None => (None, input.channel.ok_or(INVALID)?),
    };
    let (author, display) = input.author.actor()?;
    let mentioned = input
        .mentioned
        .into_iter()
        .map(input::AuthorInput::actor)
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let from = input.from.into_option();
    let request = ConnectorPostInput {
        channel: &channel,
        key,
        from: from.as_deref(),
        id: input.id.as_deref(),
        author: &author,
        display,
        content: writes::parse_content(input.text, !input.attachments.is_empty())?,
        labels: input.labels,
        no_sync: input.no_sync,
        origin,
        mentioned,
        attachments: input.attachments,
        links: input.links,
        after: input.after.as_deref(),
        reply_to: input
            .re
            .as_deref()
            .filter(|reference| thread.as_deref() != Some(reference)),
    };
    let receipt = match (thread, intake) {
        (Some(thread), Some(intake)) => {
            Box::pin(store.import_admitted_connector_reply(&reads.board, caller, intake, &thread, request)).await
        }
        (None, Some(intake)) => {
            Box::pin(store.import_admitted_connector_root(&reads.board, caller, intake, request)).await
        }
        (Some(thread), None) => {
            store
                .import_connector_reply(&reads.board, caller, &thread, request)
                .await
        }
        (None, None) => store.import_connector_root(&reads.board, caller, request).await,
    }
    .map_err(import_error)?;
    Ok(Json(super::wire::encode(super::wire::MessageResponse {
        message: receipt.message_id,
    })?))
}

pub(super) fn import_error(error: anyhow::Error) -> ReadError {
    for cause in error.chain() {
        match cause.downcast_ref::<ThreadError>() {
            Some(ThreadError::RevisionConflict) => {
                return ReadError(StatusCode::CONFLICT, "revision_conflict", "the message changed");
            }
            Some(ThreadError::LabelConflict(_)) => {
                return ReadError(
                    StatusCode::CONFLICT,
                    "label_conflict",
                    "labels differ from the requested condition",
                );
            }
            Some(ThreadError::Deleted) => {
                return ReadError(StatusCode::BAD_REQUEST, "message_deleted", "message was deleted");
            }
            _ => (),
        }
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
            "the source already has a Board message",
        );
    }
    writes::write_error(error)
}
