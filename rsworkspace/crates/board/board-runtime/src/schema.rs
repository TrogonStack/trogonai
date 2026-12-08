use std::num::NonZeroU64;

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{self, context::PublishErrorKind, message::PublishMessage};
use board_domain::thread::{Block, ThreadAction};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use trogon_decider_nats::{StreamSubject, ensure_stream, subject_current_position};

#[derive(Debug, thiserror::Error)]
pub enum SchemaError {
    #[error("invalid schema reference, expected name@version")]
    InvalidReference,
    #[error("invalid JSON Schema definition")]
    InvalidDefinition,
    #[error("schema version is not registered")]
    NotRegistered,
    #[error("schema version already has a different definition")]
    DefinitionConflict,
    #[error("schema name changed concurrently; retry registration")]
    Contended,
    #[error("block does not match schema {reference}")]
    BlockMismatch { reference: String },
}

#[derive(Clone)]
pub struct Schemas {
    js: jetstream::Context,
    stream: jetstream::stream::Stream,
}

struct Reference<'a> {
    name: &'a str,
    version: NonZeroU64,
}

impl<'a> Reference<'a> {
    fn parse(value: &'a str) -> Result<Self> {
        let (name, raw_version) = value.rsplit_once('@').ok_or(SchemaError::InvalidReference)?;
        ensure!(
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
            SchemaError::InvalidReference
        );
        let version: NonZeroU64 = raw_version.parse().map_err(|_| SchemaError::InvalidReference)?;
        ensure!(version.to_string() == raw_version, SchemaError::InvalidReference);
        Ok(Self { name, version })
    }
    fn subject(&self) -> Result<StreamSubject> {
        Ok(StreamSubject::new(format!("trogonai.board.v1.schemas.{}", self.name))?)
    }
}

#[derive(Deserialize, Serialize)]
struct RegisteredSchema {
    version: NonZeroU64,
    definition: Value,
}

impl Schemas {
    pub async fn open(js: jetstream::Context) -> Result<Self> {
        let stream = ensure_stream(
            &js,
            jetstream::stream::Config {
                name: "BOARD_SCHEMAS".into(),
                subjects: vec!["trogonai.board.v1.schemas.*".into()],
                ..Default::default()
            },
        )
        .await?;
        Ok(Self { js, stream })
    }

    async fn find(&self, reference: &Reference<'_>) -> Result<(Option<Value>, u64)> {
        let subject = reference.subject()?;
        let head = subject_current_position(&self.stream, &subject)
            .await?
            .map(|p| p.as_u64())
            .unwrap_or(0);
        let mut next = 1;
        while next <= head {
            let msg = self
                .stream
                .get_first_raw_message_by_subject(subject.as_str(), next)
                .await?;
            let found: RegisteredSchema = serde_json::from_slice(&msg.payload)?;
            if found.version == reference.version {
                return Ok((Some(found.definition), head));
            }
            next = msg.sequence.checked_add(1).context("schema stream sequence overflow")?;
        }
        Ok((None, head))
    }

    pub async fn get(&self, name_version: &str) -> Result<Value> {
        let reference = Reference::parse(name_version)?;
        self.find(&reference)
            .await?
            .0
            .ok_or_else(|| SchemaError::NotRegistered.into())
    }

    pub async fn register(&self, name_version: &str, definition: Value) -> Result<()> {
        let reference = Reference::parse(name_version)?;
        jsonschema::validator_for(&definition).map_err(|_| SchemaError::InvalidDefinition)?;
        let record = RegisteredSchema {
            version: reference.version,
            definition,
        };
        let subject = reference.subject()?;
        let payload = serde_json::to_vec(&record)?;
        for _ in 0..8 {
            let (current, head) = self.find(&reference).await?;
            if let Some(existing) = current {
                ensure!(existing == record.definition, SchemaError::DefinitionConflict);
                return Ok(());
            }
            let message = PublishMessage::build()
                .payload(payload.clone().into())
                .expected_stream("BOARD_SCHEMAS")
                .expected_last_subject_sequence(head);
            match self.js.send_publish(subject.as_str().to_owned(), message).await?.await {
                Ok(_) => return Ok(()),
                Err(e) if e.kind() == PublishErrorKind::WrongLastSequence => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err(SchemaError::Contended.into())
    }

    pub async fn validate(&self, block: &Block) -> Result<()> {
        let schema = self.get(&block.schema).await?;
        let validator =
            jsonschema::validator_for(&schema).map_err(|e| anyhow::anyhow!("invalid registered schema: {e}"))?;
        let data = serde_json::from_str(&block.data_json).map_err(|_| SchemaError::BlockMismatch {
            reference: block.schema.clone(),
        })?;
        ensure!(
            validator.is_valid(&data),
            SchemaError::BlockMismatch {
                reference: block.schema.clone()
            }
        );
        Ok(())
    }

    pub(crate) async fn check_action(&self, action: &ThreadAction) -> Result<()> {
        match action {
            ThreadAction::Post { content, .. }
            | ThreadAction::PostWithSync { content, .. }
            | ThreadAction::CreateTask { content, .. }
            | ThreadAction::StartVercelTask {
                root: Some(board_domain::thread::VercelTaskRoot { content, .. }),
                ..
            }
            | ThreadAction::Reply { content, .. }
            | ThreadAction::ImportConnectorRoot { content, .. }
            | ThreadAction::ImportConnectorReply { content, .. }
            | ThreadAction::EditTaskRoot { content, .. }
            | ThreadAction::Edit { content, .. } => {
                for block in &content.blocks {
                    self.validate(block).await?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}
