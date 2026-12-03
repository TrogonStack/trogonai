use axum::{
    Json,
    body::Bytes,
    extract::{
        Path, State,
        rejection::{BytesRejection, PathRejection},
    },
};
use board_domain::{
    board::Permission,
    thread::{Content, Labels, ThreadAction, ThreadError},
};
use board_runtime::{
    access::Caller,
    attachments::{ATTACHMENTS_PER_MESSAGE_LIMIT, AttachmentClaims, AttachmentError, valid_attachment_id},
    board_schemas::SchemaBlockError,
    thread_history::ThreadHistory,
};
use connectrpc::ErrorCode;
use http::{HeaderMap, StatusCode};
use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use serde_json::{Value, json};
use std::sync::Arc;

use super::{
    ReadError, Reads,
    attachments::attachment_error,
    authenticate_scoped,
    identity::{caller_wire_principal, refresh_message_authors},
    load_block_reader, lookup_error,
    mentions::{self, MAX_MESSAGE_TEXT_UTF16},
    message_view,
    scope::{Scope, channel_of},
};

pub(super) const INVALID: ReadError = ReadError(
    StatusCode::BAD_REQUEST,
    "invalid_request",
    "invalid message write parameters",
);
pub(super) const FORBIDDEN: ReadError = ReadError(StatusCode::FORBIDDEN, "forbidden", "message write is forbidden");
const REVISION_CONFLICT: ReadError = ReadError(
    StatusCode::CONFLICT,
    "revision_conflict",
    "message changed since the requested revision",
);
const UNSUPPORTED: ReadError = ReadError(
    StatusCode::NOT_IMPLEMENTED,
    "not_supported",
    "external sync is unavailable for this write",
);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PostBody {
    #[serde(default, deserialize_with = "present")]
    channel: Option<String>,
    #[serde(default, deserialize_with = "present")]
    re: Option<String>,
    #[serde(default, deserialize_with = "present")]
    after: Option<String>,
    #[serde(default, deserialize_with = "present")]
    id: Option<String>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    labels: Labels,
    #[serde(default, rename = "noSync")]
    no_sync: bool,
    #[serde(default)]
    sync: Vec<Value>,
    #[serde(default)]
    attachments: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditBody {
    text: String,
    #[serde(default, deserialize_with = "present")]
    revision: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteBody {
    #[serde(default, deserialize_with = "present")]
    revision: Option<u64>,
}

pub(super) fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(de: D) -> Result<Option<T>, D::Error> {
    T::deserialize(de).map(Some)
}

pub(super) fn parse_body<T: DeserializeOwned>(body: &[u8]) -> Result<T, ReadError> {
    serde_json::from_slice(body).map_err(|_| INVALID)
}

fn parse_ref(id: &str) -> Result<(), ReadError> {
    if id.is_empty() || id.encode_utf16().count() > 128 || id.contains('\0') {
        return Err(INVALID);
    }
    Ok(())
}

pub(super) fn parse_content(text: String, has_attachments: bool) -> Result<Content, ReadError> {
    if (!has_attachments && text.trim().is_empty()) || text.contains('\0') {
        return Err(INVALID);
    }
    if text.encode_utf16().count() > MAX_MESSAGE_TEXT_UTF16 {
        return Err(ReadError(
            StatusCode::BAD_REQUEST,
            "text_too_long",
            "message text is at most 10000 characters",
        ));
    }
    Ok(Content {
        markdown: text,
        ..Default::default()
    })
}

pub(super) fn validates_channel(channel: &str) -> bool {
    channel.len() <= 2048 && channel.split('/').all(|segment| ascii_name(segment, b"_-"))
}

fn ascii_name(value: &str, punctuation: &[u8]) -> bool {
    let alphanumeric = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    value.bytes().next().is_some_and(alphanumeric) && value.bytes().all(|b| alphanumeric(b) || punctuation.contains(&b))
}

pub(super) fn validates_labels(labels: &Labels) -> bool {
    labels.iter().all(|(key, value)| {
        valid_label_key(key) && value.encode_utf16().count() <= 256 && !value.chars().any(char::is_control)
    })
}

pub(super) fn valid_label_key(key: &str) -> bool {
    key.len() <= 64 && ascii_name(key, b"_.-") && !matches!(key, "constructor" | "prototype")
}

pub(super) fn canonical_client_id(id: String, reads: &Reads, caller: &Caller) -> Result<String, ReadError> {
    if id.is_empty() || id.encode_utf16().count() > 200 || id.contains('\0') || id.starts_with("sync:") {
        return Err(INVALID);
    }
    if let Some(key) = id.strip_prefix("key:") {
        let actor = caller.actor();
        let native = actor.split_once('+').map_or(actor.as_str(), |(principal, _)| principal);
        let (owner, hash) = key.rsplit_once(':').ok_or(INVALID)?;
        if hash.len() != 32 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(INVALID);
        }
        if owner == native {
            return Ok(id);
        }
        return (owner == caller_wire_principal(reads, caller))
            .then(|| format!("key:{native}:{hash}"))
            .ok_or(INVALID);
    }
    let bytes = id.as_bytes();
    if bytes.len() == 36
        && bytes[14] == b'8'
        && bytes.iter().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                *b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
    {
        return Err(INVALID);
    }
    Ok(id)
}

pub(super) async fn authenticate_write(
    reads: &Reads,
    headers: HeaderMap,
) -> Result<(Caller, Option<Scope>), ReadError> {
    if headers.contains_key("board-watcher") {
        return Err(ReadError(
            StatusCode::NOT_IMPLEMENTED,
            "not_supported",
            "watcher writes are unsupported",
        ));
    }
    authenticate_scoped(reads, headers).await
}

pub(super) async fn resolve(reads: &Reads, caller: &Caller, id: &str) -> Result<(String, ThreadHistory), ReadError> {
    parse_ref(id)?;
    let store = &reads.gateway.store;
    let thread = store
        .resolve_thread_id(&reads.board, &caller.access, id)
        .await
        .map_err(lookup_error)?;
    let history = store
        .read_thread_history(&reads.board, caller, &thread)
        .await
        .map_err(lookup_error)?;
    if !history.state.messages.contains_key(id) {
        return Err(ReadError::MISSING);
    }
    Ok((thread, history))
}

pub(super) async fn create(
    State(reads): State<Arc<Reads>>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<Value>), ReadError> {
    let (caller, scope) = authenticate_write(&reads, headers).await?;
    let mut input: PostBody = parse_body(&body.map_err(|_| INVALID)?)?;
    input.id = input
        .id
        .map(|id| canonical_client_id(id, &reads, &caller))
        .transpose()?;
    if !input.sync.is_empty() {
        return Err(UNSUPPORTED);
    }
    if input.attachments.len() > ATTACHMENTS_PER_MESSAGE_LIMIT
        || input.attachments.iter().any(|id| !valid_attachment_id(id))
        || !validates_labels(&input.labels)
    {
        return Err(INVALID);
    }
    let mut content = parse_content(input.text, !input.attachments.is_empty())?;
    let (thread, action, authorized_channel, settled) = match (input.channel, input.re) {
        (Some(channel), None) if input.after.is_none() && validates_channel(&channel) => {
            let authorized_channel = channel.parse().map_err(|_| INVALID)?;
            let settled = mentions::settle(&reads, &caller, scope.as_ref(), &mut content, None).await?;
            (
                String::new(),
                ThreadAction::Post {
                    channel,
                    content,
                    labels: input.labels,
                },
                authorized_channel,
                settled,
            )
        }
        (None, Some(re)) => {
            let (thread, history) = resolve(&reads, &caller, &re).await?;
            let channel = channel_of(&history.state)?;
            if let Some(scope) = &scope {
                scope.for_read(&caller, &channel)?;
            }
            if let Some(anchor) = &input.after {
                parse_ref(anchor)?;
                if !history.state.messages.contains_key(anchor) {
                    return Err(ReadError(
                        StatusCode::BAD_REQUEST,
                        "invalid_after",
                        "after is not a message of this thread",
                    ));
                }
            }
            let settled = mentions::settle(&reads, &caller, scope.as_ref(), &mut content, Some(&history)).await?;
            let reply_to = (re != thread).then_some(re);
            (
                thread,
                ThreadAction::Reply {
                    no_sync: Some(input.no_sync),
                    id: String::new(),
                    reply_to,
                    after: input.after,
                    content,
                    labels: input.labels,
                },
                channel,
                settled,
            )
        }
        _ => return Err(INVALID),
    };
    let scoped = scope
        .as_ref()
        .map(|scope| scope.for_channel(&caller, &authorized_channel));
    let writer = scoped.as_ref().unwrap_or(&caller);
    let store = &reads.gateway.store;
    let receipt = Box::pin(store.write_vercel_message_with_attachments(
        &reads.board,
        writer,
        &thread,
        input.id,
        action,
        AttachmentClaims {
            ids: input.attachments,
            same_channel_only: scope.is_some(),
        },
    ))
    .await
    .map_err(write_error)?;
    let history = store
        .read_thread_history(&reads.board, writer, &receipt.thread_id)
        .await
        .map_err(lookup_error)?;
    if scope.is_some() && history.state.channel.as_deref() != Some(authorized_channel.as_str()) {
        return Err(ReadError::MISSING);
    }
    let message = history
        .state
        .messages
        .get(&receipt.message_id)
        .ok_or(ReadError::MISSING)?;
    let mut blocks = None;
    load_block_reader(&reads, &mut blocks, [message]).await?;
    let mut view = message_view(&history, &receipt.thread_id, message, blocks.as_ref());
    refresh_message_authors(&reads, &caller, scope.as_ref(), [&mut view]).await?;
    let mut response = json!({ "message": view });
    settled.add_to(
        &mut response,
        message.content.as_ref().map_or("", |content| &content.markdown),
    );
    Ok((StatusCode::CREATED, Json(response)))
}

pub(super) async fn edit(
    State(reads): State<Arc<Reads>>,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_write(&reads, headers).await?;
    let Path(id) = path.map_err(|_| INVALID)?;
    let input: EditBody = parse_body(&body.map_err(|_| INVALID)?)?;
    let content = parse_content(input.text, false)?;
    Box::pin(change(
        &reads,
        &caller,
        scope.as_ref(),
        &id,
        input.revision,
        Some(content),
    ))
    .await
}

pub(super) async fn delete(
    State(reads): State<Arc<Reads>>,
    path: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<Value>, ReadError> {
    let (caller, scope) = authenticate_write(&reads, headers).await?;
    let Path(id) = path.map_err(|_| INVALID)?;
    let body = body.map_err(|_| INVALID)?;
    let input: DeleteBody = if body.is_empty() {
        DeleteBody::default()
    } else {
        parse_body(&body)?
    };
    Box::pin(change(&reads, &caller, scope.as_ref(), &id, input.revision, None)).await
}

async fn change(
    reads: &Reads,
    caller: &Caller,
    scope: Option<&Scope>,
    id: &str,
    revision: Option<u64>,
    mut content: Option<Content>,
) -> Result<Json<Value>, ReadError> {
    if revision.is_some_and(|revision| !(1..=9_007_199_254_740_991).contains(&revision)) {
        return Err(INVALID);
    }
    let store = &reads.gateway.store;
    let (thread, mut history) = resolve(reads, caller, id).await?;
    let mut mentions = None;
    for _ in 0..8 {
        let message = history.state.messages.get(id).ok_or(ReadError::MISSING)?;
        let channel = channel_of(&history.state)?;
        let limited = scope.map(|scope| scope.for_read(caller, &channel)).transpose()?;
        let writer = limited.as_ref().unwrap_or(caller);
        let permissions = store
            .channel_access(&reads.board, &writer.access, &channel)
            .await
            .map_err(lookup_error)?
            .permissions;
        if !permissions.contains(&Permission::Read) {
            return Err(ReadError::MISSING);
        }
        if !permissions.contains(&Permission::Post) || !writer.authored_message(&message.author) {
            return Err(FORBIDDEN);
        }
        if revision.is_some_and(|revision| history.messages[id].revision != revision) {
            return Err(REVISION_CONFLICT);
        }
        if message.is_deleted() {
            if content.is_none() {
                return Ok(Json(json!({"ok":true})));
            }
            return Err(ReadError(
                StatusCode::BAD_REQUEST,
                "message_deleted",
                "message was deleted",
            ));
        }
        // A Vercel revision names an edit or delete. Native revision also changes for labels.
        // Recheck the content revision after a native conflict before retrying with the new guard.
        let if_revision = Some(message.revision);
        let action = match &mut content {
            Some(content) => {
                if message
                    .content
                    .as_ref()
                    .is_some_and(|existing| !existing.blocks.is_empty())
                {
                    return Err(ReadError(
                        StatusCode::NOT_IMPLEMENTED,
                        "not_supported",
                        "this edit would remove native message blocks",
                    ));
                }
                if mentions.is_none() {
                    mentions = Some(super::mentions::settle(reads, caller, scope, content, Some(&history)).await?);
                }
                ThreadAction::Edit {
                    id: id.into(),
                    if_revision,
                    content: content.clone(),
                }
            }
            None => ThreadAction::Delete {
                id: id.into(),
                if_revision,
            },
        };
        match Box::pin(store.write_vercel_message(&reads.board, writer, &thread, None, action)).await {
            Ok(_) => {
                let mut response = json!({"ok": true});
                if let (Some(mentions), Some(content)) = (mentions, content) {
                    mentions.add_to(&mut response, &content.markdown);
                }
                return Ok(Json(response));
            }
            Err(error)
                if error.chain().any(|cause| {
                    matches!(
                        cause.downcast_ref::<ThreadError>(),
                        Some(ThreadError::RevisionConflict | ThreadError::Deleted)
                    )
                }) =>
            {
                history = store
                    .read_thread_history(&reads.board, caller, &thread)
                    .await
                    .map_err(lookup_error)?;
            }
            Err(error) => return Err(write_error(error)),
        }
    }
    Err(ReadError::UNAVAILABLE)
}

pub(super) fn write_error(error: anyhow::Error) -> ReadError {
    if error.downcast_ref::<AttachmentError>().is_some() {
        return attachment_error(error);
    }
    if let Some(error) = error.downcast_ref::<SchemaBlockError>() {
        let (code, message) = match error {
            SchemaBlockError::InvalidFence => ("invalid_block", "schema blocks need a closed fence and a name@version"),
            SchemaBlockError::InvalidData => ("invalid_block", "schema block must hold a JSON object"),
            SchemaBlockError::Mismatch => ("invalid_block", "schema block does not match its definition"),
            SchemaBlockError::NotFound => ("schema_not_found", "block schema not found"),
        };
        return ReadError(StatusCode::BAD_REQUEST, code, message);
    }
    for cause in error.chain() {
        match cause.downcast_ref::<ThreadError>() {
            Some(ThreadError::ReplyConflict) => {
                return ReadError(
                    StatusCode::CONFLICT,
                    "newer_message",
                    "a newer message is already in this thread",
                );
            }
            Some(ThreadError::KeyConflict) => {
                return ReadError(
                    StatusCode::CONFLICT,
                    "duplicate_id",
                    "that id was already used for a different write",
                );
            }
            _ => (),
        }
    }
    match crate::rpc::service_error(error).code {
        ErrorCode::NotFound => ReadError::MISSING,
        ErrorCode::PermissionDenied => FORBIDDEN,
        ErrorCode::InvalidArgument => INVALID,
        _ => ReadError::UNAVAILABLE,
    }
}
