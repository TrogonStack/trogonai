use std::num::NonZeroU64;

use anyhow::{Result, ensure};
use async_nats::jetstream;
use board_domain::schema_registry::{
    LegacySchemaVersion, RegisterSchemaVersion, SchemaDecideError, SchemaVersions, v1::SchemaEvent,
};
use board_domain::thread::{Block, ThreadAction};
use serde_json::Value;
use trogon_decider_nats::{StreamSubject, ensure_stream};
use trogon_decider_runtime::{CommandError, CommandExecution, ConflictRetryLimit};

use crate::legacy_journal::{Journal, JournalError, LegacyEvent, LegacyRecord, legacy_event};

mod constants;

use constants::{RETRIES, STREAM, SUBJECT_PREFIX};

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

/// Registered versions of every named block schema, one stream subject per name.
#[derive(Clone)]
pub struct Schemas {
    journal: Journal,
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
        Ok(StreamSubject::new(format!("{SUBJECT_PREFIX}.{}", self.name))?)
    }
}

/// Versions registered before the decider runtime are JSON [`LegacySchemaVersion`] records.
fn legacy(record: LegacyRecord<'_>) -> Result<LegacyEvent, String> {
    legacy_event(
        &LegacySchemaVersion::decode(record.payload)
            .map_err(|error| error.to_string())?
            .into_event(),
    )
}

impl Schemas {
    pub async fn open(js: jetstream::Context) -> Result<Self> {
        let stream = ensure_stream(
            &js,
            jetstream::stream::Config {
                name: STREAM.into(),
                subjects: vec![format!("{SUBJECT_PREFIX}.*")],
                ..Default::default()
            },
        )
        .await?;
        Ok(Self {
            journal: Journal::new(js, stream, STREAM, legacy),
        })
    }

    async fn versions(&self, reference: &Reference<'_>) -> Result<SchemaVersions> {
        let (_, versions) = self
            .journal
            .replay::<SchemaEvent, _>(&reference.subject()?, 0, SchemaVersions::default())
            .await?;
        Ok(versions)
    }

    pub async fn get(&self, name_version: &str) -> Result<Value> {
        let reference = Reference::parse(name_version)?;
        self.versions(&reference)
            .await?
            .get(reference.version)
            .cloned()
            .ok_or_else(|| SchemaError::NotRegistered.into())
    }

    /// Registers an immutable schema version. Registering the same definition again succeeds.
    pub async fn register(&self, name_version: &str, definition: Value) -> Result<()> {
        let reference = Reference::parse(name_version)?;
        jsonschema::validator_for(&definition).map_err(|_| SchemaError::InvalidDefinition)?;
        let command = RegisterSchemaVersion {
            subject: reference.subject()?.as_str().to_owned(),
            version: reference.version,
            definition,
        };
        let execution =
            CommandExecution::new(&self.journal, &command).with_conflict_retry(ConflictRetryLimit::try_new(RETRIES)?);
        match Box::pin(execution.execute()).await {
            Ok(_) | Err(CommandError::Decide(SchemaDecideError::AlreadyRegistered)) => Ok(()),
            Err(CommandError::Decide(SchemaDecideError::DefinitionConflict)) => {
                Err(SchemaError::DefinitionConflict.into())
            }
            Err(CommandError::Append(JournalError::Conflict) | CommandError::PreconditionConflict(_)) => {
                Err(SchemaError::Contended.into())
            }
            Err(error) => Err(error.into()),
        }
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
