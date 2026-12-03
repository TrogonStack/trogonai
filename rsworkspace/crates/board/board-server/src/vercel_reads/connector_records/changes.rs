use std::collections::BTreeMap;

use axum::Json;
use board_runtime::{
    access::Caller,
    connector_change::{ConnectorChangeInput, ConnectorMutationInput, ConnectorReaction, ConnectorTargetInput},
};
use serde::Serialize;
use serde_json::Value;

use super::{FORBIDDEN, INVALID, ReadError, Reads, import_error, input, writes};

#[derive(Serialize)]
struct ChangeResponse {
    message: Option<String>,
}

enum Target {
    Message(String),
    Origin { thread: String, message: String },
}

impl Target {
    fn borrowed(&self) -> ConnectorTargetInput<'_> {
        match self {
            Self::Message(id) => ConnectorTargetInput::Message(id),
            Self::Origin { thread, message } => ConnectorTargetInput::Origin { thread, message },
        }
    }
}

async fn target(
    reads: &Reads,
    caller: &Caller,
    message: &Option<String>,
    origin: &Option<input::ChangeOriginInput>,
) -> Result<Option<Target>, ReadError> {
    match (message, origin) {
        (Some(message), None)
            if !message.is_empty() && message.encode_utf16().count() <= 128 && !message.contains('\0') =>
        {
            Ok(Some(Target::Message(message.clone())))
        }
        (None, Some(origin))
            if (3..=300).contains(&origin.thread.encode_utf16().count()) && !origin.thread.contains('\0') =>
        {
            let message = match &origin.message {
                Some(message) if (1..=300).contains(&message.encode_utf16().count()) && !message.contains('\0') => {
                    message.clone()
                }
                Some(_) => return Err(INVALID),
                None => {
                    let Some((root, _)) = reads
                        .gateway
                        .store
                        .find_connector_root(&reads.board, caller, &origin.thread, None)
                        .await
                        .map_err(import_error)?
                    else {
                        return Ok(None);
                    };
                    let (_, history) = writes::resolve(reads, caller, &root).await?;
                    history
                        .state
                        .root()
                        .and_then(|root| root.sync_import.as_ref())
                        .and_then(|metadata| metadata.origin.as_ref())
                        .filter(|stored| stored.thread() == origin.thread)
                        .ok_or(INVALID)?
                        .message()
                        .into()
                }
            };
            Ok(Some(Target::Origin {
                thread: origin.thread.clone(),
                message,
            }))
        }
        _ => Err(INVALID),
    }
}

async fn apply(
    reads: &Reads,
    caller: &Caller,
    key: &str,
    changed: input::ChangedInput,
    change: ConnectorMutationInput,
) -> Result<Json<Value>, ReadError> {
    let (author, display) = changed.author.actor()?;
    let from = changed.from.into_option();
    if !author.strip_prefix(&format!("{key}:")).is_some_and(|id| !id.is_empty())
        || from.as_deref().is_some_and(|from| from != key)
    {
        return Err(FORBIDDEN);
    }
    let Some(target) = target(reads, caller, &changed.message, &changed.origin).await? else {
        return Ok(Json(super::super::wire::encode(ChangeResponse { message: None })?));
    };
    let message = reads
        .gateway
        .store
        .change_connector_message(
            &reads.board,
            caller,
            ConnectorChangeInput {
                key,
                from: from.as_deref(),
                author: &author,
                display,
                target: target.borrowed(),
                change,
            },
        )
        .await
        .map_err(import_error)?;
    Ok(Json(super::super::wire::encode(ChangeResponse { message })?))
}

fn revision(revision: Option<u64>) -> Result<Option<u64>, ReadError> {
    if revision == Some(0) {
        return Err(INVALID);
    }
    Ok(revision)
}

pub(super) async fn edit(
    reads: &Reads,
    caller: &Caller,
    key: &str,
    input: input::EditInput,
) -> Result<Json<Value>, ReadError> {
    if input.mentioned.len() > 50
        || input.source.as_ref().is_some_and(|source| {
            source.key != key
                || !(3..=300).contains(&source.channel.encode_utf16().count())
                || !(3..=300).contains(&source.thread.encode_utf16().count())
                || input
                    .changed
                    .origin
                    .as_ref()
                    .is_some_and(|origin| origin.thread != source.thread)
        })
    {
        return Err(INVALID);
    }
    let mentioned = input
        .mentioned
        .into_iter()
        .map(input::AuthorInput::actor)
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    apply(
        reads,
        caller,
        key,
        input.changed,
        ConnectorMutationInput::Edit {
            content: writes::parse_content(input.text, false)?,
            revision: revision(input.revision)?,
            mentioned,
        },
    )
    .await
}

pub(super) async fn delete(
    reads: &Reads,
    caller: &Caller,
    key: &str,
    input: input::DeleteInput,
) -> Result<Json<Value>, ReadError> {
    apply(
        reads,
        caller,
        key,
        input.changed,
        ConnectorMutationInput::Delete {
            revision: revision(input.revision)?,
        },
    )
    .await
}

pub(super) async fn react(
    reads: &Reads,
    caller: &Caller,
    key: &str,
    input: input::ReactInput,
) -> Result<Json<Value>, ReadError> {
    apply(
        reads,
        caller,
        key,
        input.changed,
        ConnectorMutationInput::React {
            emoji: input.emoji,
            change: if input.remove {
                ConnectorReaction::Remove
            } else {
                ConnectorReaction::Add
            },
        },
    )
    .await
}

pub(super) async fn labels(
    reads: &Reads,
    caller: &Caller,
    key: &str,
    input: input::LabelsInput,
) -> Result<Json<Value>, ReadError> {
    if !writes::validates_labels(&input.set)
        || input.unset.iter().any(|key| !writes::valid_label_key(key))
        || input.expected.iter().any(|(key, value)| {
            !writes::valid_label_key(key)
                || value
                    .as_ref()
                    .is_some_and(|value| value.encode_utf16().count() > 256 || value.contains('\0'))
        })
    {
        return Err(INVALID);
    }
    let mut changes: BTreeMap<_, _> = input.set.into_iter().map(|(key, value)| (key, Some(value))).collect();
    changes.extend(input.unset.into_iter().map(|key| (key, None)));
    apply(
        reads,
        caller,
        key,
        input.changed,
        ConnectorMutationInput::Labels {
            changes,
            expected: input.expected,
        },
    )
    .await
}

pub(super) async fn links(
    reads: &Reads,
    caller: &Caller,
    key: &str,
    input: input::LinksInput,
) -> Result<Json<Value>, ReadError> {
    if input.links.len() > 10 {
        return Err(INVALID);
    }
    apply(
        reads,
        caller,
        key,
        input.changed,
        ConnectorMutationInput::Links { links: input.links },
    )
    .await
}
