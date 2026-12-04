mod blocks;
mod definition;
mod value;

pub use blocks::{BlockReader, SchemaBlockError};

use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{Context as JetStream, context::PublishErrorKind, message::PublishMessage, stream};
use board_domain::{board::Principal, thread::ActorProfile};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::OnceCell;
use trogon_decider_nats::{StreamSubject, ensure_stream, subject_current_position};

mod constants;
use constants::{
    COMMIT_SHA_PATTERN, DEPLOYMENT_URL_PATTERN, GIT_COMMIT, MAX_DESCRIPTION, MAX_NAME, MAX_SCHEMAS, MAX_VERSION,
    STREAM, SUBJECT_PREFIX, VERCEL_DEPLOYMENT,
};

#[derive(Clone)]
pub struct BoardSchemas {
    js: JetStream,
    stream: Arc<OnceCell<stream::Stream>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct NewSchema {
    pub name: String,
    pub version: u32,
    pub description: Option<String>,
    pub schema: Value,
}

#[derive(Debug, PartialEq, Eq)]
pub struct DataSchema {
    pub definition: NewSchema,
    pub registered_by: Option<String>,
    pub registered_principal: Option<Principal>,
    pub registered_profile: Option<ActorProfile>,
    pub registered_at_ms: Option<u64>,
}

impl DataSchema {
    pub fn id(&self) -> String {
        format!("{}@{}", self.definition.name, self.definition.version)
    }

    pub fn built_in(&self) -> bool {
        self.registered_by.is_none()
    }

    pub fn registered_at_rfc3339(&self) -> Option<String> {
        let milliseconds = i64::try_from(self.registered_at_ms?).ok()?;
        let at = chrono::DateTime::from_timestamp_millis(milliseconds)?;
        Some(at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
    }
}

#[derive(Debug)]
pub struct SchemaRegistration {
    pub schema: DataSchema,
    pub created: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum BoardSchemaError {
    #[error("invalid schema id")]
    InvalidId,
    #[error("invalid schema description")]
    InvalidDescription,
    #[error("invalid schema definition")]
    InvalidDefinition,
    #[error("schema not found")]
    NotFound,
    #[error("built-in schema name is reserved")]
    Reserved,
    #[error("schema version is registered with another definition")]
    ImmutableDefinition,
    #[error("schema version is registered with another description")]
    ImmutableDescription,
    #[error("a board can register up to {MAX_SCHEMAS} schema versions")]
    TooMany,
    #[error("board schema registry changed concurrently; retry registration")]
    Contended,
}

#[derive(Deserialize, Serialize)]
struct RegisteredSchema {
    definition: NewSchema,
    actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    principal: Option<Principal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    profile: Option<ActorProfile>,
    at_ms: u64,
}

impl From<RegisteredSchema> for DataSchema {
    fn from(record: RegisteredSchema) -> Self {
        Self {
            definition: record.definition,
            registered_by: Some(record.actor),
            registered_principal: record.principal,
            registered_profile: record.profile,
            registered_at_ms: Some(record.at_ms),
        }
    }
}

impl BoardSchemas {
    pub(crate) fn new(js: JetStream) -> Self {
        Self {
            js,
            stream: Arc::default(),
        }
    }

    async fn stream(&self) -> Result<&stream::Stream> {
        self.stream
            .get_or_try_init(|| async {
                ensure_stream(
                    &self.js,
                    stream::Config {
                        name: STREAM.into(),
                        subjects: vec![format!("{SUBJECT_PREFIX}.*")],
                        ..Default::default()
                    },
                )
                .await
            })
            .await
            .map_err(Into::into)
    }

    async fn registrations(&self, subject: &StreamSubject) -> Result<(Vec<RegisteredSchema>, u64)> {
        let stream = self.stream().await?;
        let head = subject_current_position(stream, subject)
            .await?
            .map_or(0, |position| position.as_u64());
        let mut registrations = Vec::new();
        let mut next = 1;
        while next <= head {
            let message = stream.get_first_raw_message_by_subject(subject.as_str(), next).await?;
            ensure!(message.sequence <= head, "schema registry history changed");
            registrations.push(serde_json::from_slice(&message.payload)?);
            next = message
                .sequence
                .checked_add(1)
                .context("schema stream sequence overflow")?;
        }
        Ok((registrations, head))
    }

    pub async fn list(&self, board: &str) -> Result<Vec<DataSchema>> {
        let (mut registrations, _) = self.registrations(&board_subject(board)?).await?;
        registrations.sort_unstable_by(|a, b| {
            a.definition
                .name
                .cmp(&b.definition.name)
                .then(a.definition.version.cmp(&b.definition.version))
        });
        Ok(built_ins()?
            .into_iter()
            .chain(registrations.into_iter().map(DataSchema::from))
            .collect())
    }

    pub async fn get(&self, board: &str, id: &str) -> Result<DataSchema> {
        let subject = board_subject(board)?;
        let (name, version) = parse_id(id).ok_or(BoardSchemaError::InvalidId)?;
        if let Some(schema) = built_ins()?
            .into_iter()
            .find(|schema| schema.definition.name == name && schema.definition.version == version)
        {
            return Ok(schema);
        }
        self.registrations(&subject)
            .await?
            .0
            .into_iter()
            .find(|record| record.definition.name == name && record.definition.version == version)
            .map(DataSchema::from)
            .ok_or_else(|| BoardSchemaError::NotFound.into())
    }

    pub async fn register(&self, board: &str, actor: &str, definition: NewSchema) -> Result<SchemaRegistration> {
        self.register_with_creator(board, actor, None, None, definition).await
    }

    pub async fn register_as(
        &self,
        board: &str,
        caller: &crate::access::Caller,
        definition: NewSchema,
    ) -> Result<SchemaRegistration> {
        self.register_with_creator(
            board,
            &caller.actor(),
            Some(&caller.access.principal),
            caller.actor_profile(),
            definition,
        )
        .await
    }

    async fn register_with_creator(
        &self,
        board: &str,
        actor: &str,
        principal: Option<&Principal>,
        profile: Option<ActorProfile>,
        definition: NewSchema,
    ) -> Result<SchemaRegistration> {
        let subject = board_subject(board)?;
        ensure!(!actor.is_empty(), crate::InvalidRequest("invalid schema actor"));
        ensure!(
            valid_name(&definition.name) && (1..=MAX_VERSION).contains(&definition.version),
            BoardSchemaError::InvalidId
        );
        ensure!(
            definition.description.as_ref().is_none_or(|description| {
                !description.is_empty()
                    && !description.contains('\0')
                    && description.encode_utf16().count() <= MAX_DESCRIPTION
            }),
            BoardSchemaError::InvalidDescription
        );
        ensure!(
            !matches!(definition.name.as_str(), GIT_COMMIT | VERCEL_DEPLOYMENT),
            BoardSchemaError::Reserved
        );
        ensure!(
            definition::valid(&definition.schema),
            BoardSchemaError::InvalidDefinition
        );

        // All versions share one subject per board, so the same CAS protects the registry limit
        // and version immutability across gateways.
        for _ in 0..8 {
            let (registrations, head) = self.registrations(&subject).await?;
            let count = registrations.len();
            if let Some(existing) = registrations.into_iter().find(|record| {
                record.definition.name == definition.name && record.definition.version == definition.version
            }) {
                ensure!(
                    definition::equivalent(&existing.definition.schema, &definition.schema),
                    BoardSchemaError::ImmutableDefinition
                );
                ensure!(
                    existing.definition.description == definition.description,
                    BoardSchemaError::ImmutableDescription
                );
                return Ok(SchemaRegistration {
                    schema: existing.into(),
                    created: false,
                });
            }
            ensure!(count < MAX_SCHEMAS, BoardSchemaError::TooMany);

            let record = RegisteredSchema {
                definition: definition.clone(),
                actor: actor.to_owned(),
                principal: principal.cloned(),
                profile: profile.clone(),
                at_ms: u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?,
            };
            let publish = PublishMessage::build()
                .payload(serde_json::to_vec(&record)?.into())
                .expected_stream(STREAM)
                .expected_last_subject_sequence(head);
            match self.js.send_publish(subject.as_str().to_owned(), publish).await?.await {
                Ok(_) => {
                    return Ok(SchemaRegistration {
                        schema: record.into(),
                        created: true,
                    });
                }
                Err(error) if error.kind() == PublishErrorKind::WrongLastSequence => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(BoardSchemaError::Contended.into())
    }
}

fn board_subject(board: &str) -> Result<StreamSubject> {
    crate::board_id(board)?;
    Ok(StreamSubject::new(format!("{SUBJECT_PREFIX}.{board}"))?)
}

fn valid_name(name: &str) -> bool {
    name.len() <= MAX_NAME
        && name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-'))
}

fn parse_id(id: &str) -> Option<(&str, u32)> {
    let (name, raw_version) = id.split_once('@')?;
    let version: u32 = raw_version.parse().ok()?;
    (valid_name(name) && (1..=MAX_VERSION).contains(&version) && version.to_string() == raw_version)
        .then_some((name, version))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StringSchema {
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pattern: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_length: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_length: Option<usize>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ObjectSchema {
    #[serde(rename = "type")]
    kind: &'static str,
    additional_properties: bool,
    required: Vec<&'static str>,
    properties: std::collections::BTreeMap<&'static str, StringSchema>,
}

fn sha_schema() -> StringSchema {
    StringSchema {
        kind: "string",
        pattern: Some(COMMIT_SHA_PATTERN),
        description: Some("Full lowercase commit SHA"),
        format: None,
        min_length: None,
        max_length: None,
    }
}

fn built_ins() -> Result<[DataSchema; 2]> {
    let commit = ObjectSchema {
        kind: "object",
        additional_properties: false,
        required: vec!["sha", "title"],
        properties: [
            ("sha", sha_schema()),
            (
                "title",
                StringSchema {
                    kind: "string",
                    pattern: None,
                    description: None,
                    format: None,
                    min_length: Some(1),
                    max_length: Some(1024),
                },
            ),
        ]
        .into(),
    };
    let deployment = ObjectSchema {
        kind: "object",
        additional_properties: false,
        required: vec!["url"],
        properties: [
            (
                "url",
                StringSchema {
                    kind: "string",
                    pattern: Some(DEPLOYMENT_URL_PATTERN),
                    description: None,
                    format: Some("uri"),
                    min_length: None,
                    max_length: Some(2048),
                },
            ),
            ("gitSha", sha_schema()),
        ]
        .into(),
    };
    Ok([
        (
            GIT_COMMIT,
            "A Git commit, by its full SHA and the first line of its message.",
            serde_json::to_value(commit)?,
        ),
        (
            VERCEL_DEPLOYMENT,
            "A Vercel deployment, by its URL and optionally the commit it was built from.",
            serde_json::to_value(deployment)?,
        ),
    ]
    .map(|(name, description, schema)| DataSchema {
        definition: NewSchema {
            name: name.into(),
            version: 1,
            description: Some(description.into()),
            schema,
        },
        registered_by: None,
        registered_principal: None,
        registered_profile: None,
        registered_at_ms: None,
    }))
}
