use std::collections::BTreeMap;

use axum::Json;
use board_runtime::{
    access::Caller,
    connector_admission::ConnectorIntake,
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
    RootOrigin(String),
    Origin { thread: String, message: String },
}

impl Target {
    fn borrowed(&self) -> ConnectorTargetInput<'_> {
        match self {
            Self::Message(id) => ConnectorTargetInput::Message(id),
            Self::RootOrigin(thread) => ConnectorTargetInput::RootOrigin(thread),
            Self::Origin { thread, message } => ConnectorTargetInput::Origin { thread, message },
        }
    }
}

fn target(message: &Option<String>, origin: &Option<input::ChangeOriginInput>) -> Result<Target, ReadError> {
    match (message, origin) {
        (Some(message), None)
            if !message.is_empty() && message.encode_utf16().count() <= 128 && !message.contains('\0') =>
        {
            Ok(Target::Message(message.clone()))
        }
        (None, Some(origin))
            if (3..=300).contains(&origin.thread.encode_utf16().count()) && !origin.thread.contains('\0') =>
        {
            let message = match &origin.message {
                Some(message) if (1..=300).contains(&message.encode_utf16().count()) && !message.contains('\0') => {
                    message.clone()
                }
                Some(_) => return Err(INVALID),
                None => return Ok(Target::RootOrigin(origin.thread.clone())),
            };
            Ok(Target::Origin {
                thread: origin.thread.clone(),
                message,
            })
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
    intake: Option<&ConnectorIntake>,
) -> Result<Json<Value>, ReadError> {
    let (author, display) = changed.author.actor()?;
    let from = changed.from.into_option();
    if !author.strip_prefix(&format!("{key}:")).is_some_and(|id| !id.is_empty())
        || from.as_deref().is_some_and(|from| from != key)
    {
        return Err(FORBIDDEN);
    }
    let target = target(&changed.message, &changed.origin)?;
    let request = ConnectorChangeInput {
        source_context: None,

        key,
        from: from.as_deref(),
        author: &author,
        display,
        target: target.borrowed(),
        change,
    };
    let store = &reads.gateway.store;
    let message = match intake {
        Some(intake) => Box::pin(store.change_admitted_connector_message(&reads.board, caller, intake, request)).await,
        None => Box::pin(store.change_connector_message(&reads.board, caller, request)).await,
    }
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
    intake: Option<&ConnectorIntake>,
) -> Result<Json<Value>, ReadError> {
    if let Some(intake) = intake
        && input.source.as_ref().is_some_and(|source| {
            source.key != key || source.channel != intake.event().channel || source.thread != intake.event().thread
        })
    {
        return Err(FORBIDDEN);
    }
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
        intake,
    )
    .await
}

pub(super) async fn delete(
    reads: &Reads,
    caller: &Caller,
    key: &str,
    input: input::DeleteInput,
    intake: Option<&ConnectorIntake>,
) -> Result<Json<Value>, ReadError> {
    apply(
        reads,
        caller,
        key,
        input.changed,
        ConnectorMutationInput::Delete {
            revision: revision(input.revision)?,
        },
        intake,
    )
    .await
}

pub(super) async fn react(
    reads: &Reads,
    caller: &Caller,
    key: &str,
    input: input::ReactInput,
    intake: Option<&ConnectorIntake>,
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
        intake,
    )
    .await
}

pub(super) async fn labels(
    reads: &Reads,
    caller: &Caller,
    key: &str,
    input: input::LabelsInput,
    intake: Option<&ConnectorIntake>,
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
        intake,
    )
    .await
}

pub(super) async fn links(
    reads: &Reads,
    caller: &Caller,
    key: &str,
    input: input::LinksInput,
    intake: Option<&ConnectorIntake>,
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
        intake,
    )
    .await
}
