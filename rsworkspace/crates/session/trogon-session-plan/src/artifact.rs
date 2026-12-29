use std::time::Duration;

use async_nats::HeaderMap;
use async_nats::header::{HeaderValue, NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, NATS_EXPECTED_STREAM, NATS_MESSAGE_ID};
use async_nats::jetstream::stream::{RawMessageErrorKind, Stream};
use async_nats::jetstream::{self, stream};
use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogon_decider_nats::{ProtectedHistoryError, require_protected_history};
use trogon_nats::DottedNatsToken;
use trogon_nats::jetstream::{PublishOutcome, is_create_stream_already_exists, is_get_stream_not_found, publish_event};

use crate::wire::agent;

mod constants;

use constants::{
    ARTIFACT_ACK_TIMEOUT, ARTIFACT_DUPLICATE_WINDOW, ARTIFACT_STREAM_MAX_BYTES, ARTIFACT_STREAM_MAX_MESSAGES,
};
pub use constants::{MAX_AGENT_CONFIGURATION_BYTES, MAX_STORED_AGENT_CONFIGURATION_BYTES};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentConfigurationArtifactStoreConfig {
    stream_name: String,
    subject_prefix: DottedNatsToken,
    minimum_replicas: usize,
}

impl AgentConfigurationArtifactStoreConfig {
    pub fn new(
        stream_name: impl Into<String>,
        subject_prefix: impl AsRef<str>,
        minimum_replicas: usize,
    ) -> Result<Self, AgentConfigurationArtifactStoreError> {
        let stream_name = stream_name.into();
        if stream_name.is_empty()
            || stream_name.len() > 128
            || !stream_name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            || !(1..=5).contains(&minimum_replicas)
        {
            return Err(AgentConfigurationArtifactStoreError::InvalidConfig);
        }
        let subject_prefix =
            DottedNatsToken::new(subject_prefix).map_err(|_| AgentConfigurationArtifactStoreError::InvalidConfig)?;
        if subject_prefix.as_str().starts_with('$') {
            return Err(AgentConfigurationArtifactStoreError::InvalidConfig);
        }
        Ok(Self {
            stream_name,
            subject_prefix,
            minimum_replicas,
        })
    }

    pub fn stream_name(&self) -> &str {
        &self.stream_name
    }

    pub fn subject_prefix(&self) -> &str {
        self.subject_prefix.as_str()
    }

    pub fn minimum_replicas(&self) -> usize {
        self.minimum_replicas
    }

    fn subject_pattern(&self) -> String {
        format!("{}.>", self.subject_prefix)
    }

    fn subject(&self, digest: &VerifiedAgentConfigurationDigest) -> String {
        format!("{}.{}", self.subject_prefix, digest.hex())
    }

    fn message_id(&self, digest: &VerifiedAgentConfigurationDigest) -> String {
        format!("agent-configuration-sha256-{}", digest.hex())
    }

    fn stream_config(&self) -> stream::Config {
        stream::Config {
            name: self.stream_name.clone(),
            subjects: vec![self.subject_pattern()],
            storage: stream::StorageType::File,
            persist_mode: Some(stream::PersistenceMode::Default),
            retention: stream::RetentionPolicy::Limits,
            discard: stream::DiscardPolicy::New,
            max_age: Duration::ZERO,
            max_bytes: ARTIFACT_STREAM_MAX_BYTES,
            max_messages: ARTIFACT_STREAM_MAX_MESSAGES,
            max_message_size: MAX_STORED_AGENT_CONFIGURATION_BYTES as i32,
            max_messages_per_subject: 0,
            deny_delete: true,
            deny_purge: true,
            allow_rollup: false,
            allow_atomic_publish: true,
            allow_message_ttl: false,
            allow_message_schedules: false,
            allow_message_counter: false,
            no_ack: false,
            sealed: false,
            duplicate_window: ARTIFACT_DUPLICATE_WINDOW,
            num_replicas: self.minimum_replicas,
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AgentConfigurationArtifactStoreError {
    #[error("invalid Agent configuration artifact store configuration")]
    InvalidConfig,
    #[error("Agent configuration artifact storage is missing")]
    MissingStorage,
    #[error("Agent configuration artifact storage is unavailable")]
    Unavailable,
    #[error("Agent configuration artifact storage is not protected: {0}")]
    Unprotected(#[from] ProtectedHistoryError),
    #[error("Agent configuration artifact storage profile does not match its explicit configuration")]
    ProfileMismatch,
    #[error("Agent configuration artifact storage was replaced")]
    IdentityMismatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentConfigurationArtifactWriteOutcome {
    Created,
    AlreadyExists,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AgentConfigurationArtifactWriteError {
    #[error("invalid StoredAgentConfiguration artifact")]
    InvalidArtifact,
    #[error("StoredAgentConfiguration digest does not match its exact configuration bytes")]
    DigestMismatch,
    #[error("the content address already stores a different artifact")]
    Conflict,
    #[error("the artifact write was not acknowledged")]
    Unacknowledged,
    #[error(transparent)]
    Store(#[from] AgentConfigurationArtifactStoreError),
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AgentConfigurationArtifactReadError {
    #[error("invalid AgentConfigurationRef")]
    InvalidReference,
    #[error("no StoredAgentConfiguration exists for the exact content address")]
    NotFound,
    #[error("the stored Agent configuration artifact is malformed")]
    Malformed,
    #[error("the stored Agent configuration artifact digest does not match its exact bytes")]
    DigestMismatch,
    #[error("the content address resolves to more than one stored artifact")]
    Ambiguous,
    #[error(transparent)]
    Store(#[from] AgentConfigurationArtifactStoreError),
}

/// Explicit writer for an Agent configuration artifact owner. Possessing this
/// writer and its JetStream credentials is the storage authority. Constructing
/// it never provisions storage and does not establish Agent revision or
/// Session authority. Opening retains the broker creation identity and fails
/// closed if that stream is later replaced under the same name and profile.
#[derive(Clone)]
pub struct AgentConfigurationArtifactWriter {
    js: jetstream::Context,
    stream: Stream,
    config: AgentConfigurationArtifactStoreConfig,
}

impl AgentConfigurationArtifactWriter {
    pub async fn open(
        js: jetstream::Context,
        config: AgentConfigurationArtifactStoreConfig,
    ) -> Result<Self, AgentConfigurationArtifactStoreError> {
        let stream = open_existing_stream(&js, &config).await?;
        Ok(Self { js, stream, config })
    }

    pub fn config(&self) -> &AgentConfigurationArtifactStoreConfig {
        &self.config
    }

    /// Creates the exact content-addressed artifact once. A retry with the
    /// same digest and bytes is an idempotent success; different bytes at the
    /// same address are a conflict.
    pub async fn store_once(
        &self,
        artifact: &agent::StoredAgentConfiguration,
    ) -> Result<AgentConfigurationArtifactWriteOutcome, AgentConfigurationArtifactWriteError> {
        let digest = VerifiedAgentConfigurationDigest::for_stored(artifact)?;
        let payload = artifact.encode_to_vec();
        if payload.len() > MAX_STORED_AGENT_CONFIGURATION_BYTES {
            return Err(AgentConfigurationArtifactWriteError::InvalidArtifact);
        }
        require_current_stream(&self.stream, &self.config).await?;

        let subject = self.config.subject(&digest);
        let message_id = self.config.message_id(&digest);
        let mut headers = HeaderMap::new();
        headers.insert(
            NATS_MESSAGE_ID,
            message_id
                .parse::<HeaderValue>()
                .map_err(|_| AgentConfigurationArtifactWriteError::InvalidArtifact)?,
        );
        headers.insert(
            NATS_EXPECTED_STREAM,
            self.config
                .stream_name()
                .parse::<HeaderValue>()
                .map_err(|_| AgentConfigurationArtifactWriteError::InvalidArtifact)?,
        );
        headers.insert(NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, HeaderValue::from(0));

        match publish_event(&self.js, subject, headers, payload.clone().into(), ARTIFACT_ACK_TIMEOUT).await {
            PublishOutcome::Published(ack) => {
                if ack.stream != self.config.stream_name() || ack.sequence == 0 {
                    return Err(AgentConfigurationArtifactWriteError::Unacknowledged);
                }
                let record = read_unique_record(&self.stream, &self.config, &digest).await;
                require_current_stream(&self.stream, &self.config).await?;
                match record {
                    Ok(record) if record.payload == payload && ack.duplicate => {
                        Ok(AgentConfigurationArtifactWriteOutcome::AlreadyExists)
                    }
                    Ok(record) if record.payload == payload => Ok(AgentConfigurationArtifactWriteOutcome::Created),
                    Ok(_) => Err(AgentConfigurationArtifactWriteError::Conflict),
                    Err(ArtifactRecordError::NotFound) => Err(AgentConfigurationArtifactWriteError::Unacknowledged),
                    Err(ArtifactRecordError::Ambiguous) => Err(AgentConfigurationArtifactWriteError::Conflict),
                    Err(ArtifactRecordError::Malformed) => Err(AgentConfigurationArtifactWriteError::Conflict),
                    Err(ArtifactRecordError::Unavailable) => {
                        Err(AgentConfigurationArtifactStoreError::Unavailable.into())
                    }
                }
            }
            PublishOutcome::AckFailed(error)
                if error.kind() == jetstream::context::PublishErrorKind::WrongLastSequence =>
            {
                reconcile_existing(&self.stream, &self.config, &digest, &payload).await
            }
            PublishOutcome::AckFailed(_)
            | PublishOutcome::AckTimedOut(_)
            | PublishOutcome::PublishFailed(_)
            | PublishOutcome::StoreFailed(_) => reconcile_existing(&self.stream, &self.config, &digest, &payload).await,
        }
    }
}

/// Independently opened lookup-only reader. It never provisions storage and
/// returns no Agent revision, lifecycle, caller, plan, checkout, or runtime
/// authority. Opening retains the broker creation identity and fails closed if
/// that stream is later replaced under the same name and profile.
#[derive(Clone)]
pub struct AgentConfigurationArtifactReader {
    stream: Stream,
    config: AgentConfigurationArtifactStoreConfig,
}

impl AgentConfigurationArtifactReader {
    pub async fn open(
        js: &jetstream::Context,
        config: AgentConfigurationArtifactStoreConfig,
    ) -> Result<Self, AgentConfigurationArtifactStoreError> {
        let stream = open_existing_stream(js, &config).await?;
        Ok(Self { stream, config })
    }

    pub fn config(&self) -> &AgentConfigurationArtifactStoreConfig {
        &self.config
    }

    pub async fn lookup(
        &self,
        reference: &agent::AgentConfigurationRef,
    ) -> Result<agent::StoredAgentConfiguration, AgentConfigurationArtifactReadError> {
        let expected = VerifiedAgentConfigurationDigest::for_reference(reference)?;
        require_current_stream(&self.stream, &self.config).await?;
        let record = read_unique_record(&self.stream, &self.config, &expected)
            .await
            .map_err(AgentConfigurationArtifactReadError::from)?;
        require_current_stream(&self.stream, &self.config).await?;
        decode_stored_artifact(&record.payload, &expected)
    }
}

pub async fn provision_agent_configuration_artifact_stream(
    js: &jetstream::Context,
    config: &AgentConfigurationArtifactStoreConfig,
) -> Result<(), AgentConfigurationArtifactStoreError> {
    match js.get_stream(config.stream_name()).await {
        Ok(stream) => {
            require_current_stream(&stream, config).await?;
            return Ok(());
        }
        Err(error) if is_get_stream_not_found(&error) => {}
        Err(_) => return Err(AgentConfigurationArtifactStoreError::Unavailable),
    }

    match js.create_stream(config.stream_config()).await {
        Ok(stream) => require_current_stream(&stream, config).await,
        Err(error) if is_create_stream_already_exists(&error) => {
            let stream = js
                .get_stream(config.stream_name())
                .await
                .map_err(|_| AgentConfigurationArtifactStoreError::Unavailable)?;
            require_current_stream(&stream, config).await
        }
        Err(_) => Err(AgentConfigurationArtifactStoreError::Unavailable),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct VerifiedAgentConfigurationDigest([u8; 32]);

impl VerifiedAgentConfigurationDigest {
    fn for_reference(reference: &agent::AgentConfigurationRef) -> Result<Self, AgentConfigurationArtifactReadError> {
        let digest = reference
            .configuration_digest
            .as_option()
            .ok_or(AgentConfigurationArtifactReadError::InvalidReference)?;
        Self::parse(digest).ok_or(AgentConfigurationArtifactReadError::InvalidReference)
    }

    fn for_stored(artifact: &agent::StoredAgentConfiguration) -> Result<Self, AgentConfigurationArtifactWriteError> {
        if artifact.configuration_bytes.is_empty() || artifact.configuration_bytes.len() > MAX_AGENT_CONFIGURATION_BYTES
        {
            return Err(AgentConfigurationArtifactWriteError::InvalidArtifact);
        }
        let digest = artifact
            .configuration_digest
            .as_option()
            .ok_or(AgentConfigurationArtifactWriteError::InvalidArtifact)?;
        let digest = Self::parse(digest).ok_or(AgentConfigurationArtifactWriteError::InvalidArtifact)?;
        if digest.as_slice() != Sha256::digest(&artifact.configuration_bytes).as_slice() {
            return Err(AgentConfigurationArtifactWriteError::DigestMismatch);
        }
        Ok(digest)
    }

    fn parse(digest: &agent::Digest) -> Option<Self> {
        if digest.algorithm != "sha256" || digest.value.len() != 32 {
            return None;
        }
        let mut bytes = [0_u8; 32];
        bytes.copy_from_slice(&digest.value);
        Some(Self(bytes))
    }

    fn hex(self) -> String {
        hex::encode(self.0)
    }

    fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

async fn open_existing_stream(
    js: &jetstream::Context,
    config: &AgentConfigurationArtifactStoreConfig,
) -> Result<Stream, AgentConfigurationArtifactStoreError> {
    let stream = match js.get_stream(config.stream_name()).await {
        Ok(stream) => stream,
        Err(error) if is_get_stream_not_found(&error) => {
            return Err(AgentConfigurationArtifactStoreError::MissingStorage);
        }
        Err(_) => return Err(AgentConfigurationArtifactStoreError::Unavailable),
    };
    require_current_stream(&stream, config).await?;
    Ok(stream)
}

async fn require_current_stream(
    stream: &Stream,
    config: &AgentConfigurationArtifactStoreConfig,
) -> Result<(), AgentConfigurationArtifactStoreError> {
    let info = stream
        .get_info()
        .await
        .map_err(|_| AgentConfigurationArtifactStoreError::Unavailable)?;
    if info.created != stream.cached_info().created {
        return Err(AgentConfigurationArtifactStoreError::IdentityMismatch);
    }
    validate_stream_config(config, &info.config)
}

fn validate_stream_config(
    config: &AgentConfigurationArtifactStoreConfig,
    actual: &stream::Config,
) -> Result<(), AgentConfigurationArtifactStoreError> {
    require_protected_history(actual)?;
    if actual.name != config.stream_name()
        || actual.subjects.as_slice() != [config.subject_pattern()]
        || actual.max_message_size != MAX_STORED_AGENT_CONFIGURATION_BYTES as i32
        || actual.max_messages_per_subject > 0
        || actual.discard_new_per_subject
        || actual.max_bytes <= 0
        || actual.max_messages <= 0
        || actual.num_replicas < config.minimum_replicas()
        || actual.allow_message_schedules
        || actual.allow_message_counter
        || actual.persist_mode == Some(stream::PersistenceMode::Async)
        || actual.mirror.is_some()
        || actual.sources.as_ref().is_some_and(|sources| !sources.is_empty())
        || actual.republish.is_some()
        || !actual.template_owner.is_empty()
    {
        return Err(AgentConfigurationArtifactStoreError::ProfileMismatch);
    }
    Ok(())
}

async fn reconcile_existing(
    stream: &Stream,
    config: &AgentConfigurationArtifactStoreConfig,
    digest: &VerifiedAgentConfigurationDigest,
    payload: &[u8],
) -> Result<AgentConfigurationArtifactWriteOutcome, AgentConfigurationArtifactWriteError> {
    let record = read_unique_record(stream, config, digest).await;
    require_current_stream(stream, config).await?;
    match record {
        Ok(record) if record.payload == payload => Ok(AgentConfigurationArtifactWriteOutcome::AlreadyExists),
        Ok(_) | Err(ArtifactRecordError::Ambiguous) => Err(AgentConfigurationArtifactWriteError::Conflict),
        Err(ArtifactRecordError::NotFound) => Err(AgentConfigurationArtifactWriteError::Unacknowledged),
        Err(ArtifactRecordError::Malformed) => Err(AgentConfigurationArtifactWriteError::Conflict),
        Err(ArtifactRecordError::Unavailable) => Err(AgentConfigurationArtifactStoreError::Unavailable.into()),
    }
}

struct ArtifactRecord {
    payload: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArtifactRecordError {
    NotFound,
    Malformed,
    Ambiguous,
    Unavailable,
}

impl From<ArtifactRecordError> for AgentConfigurationArtifactReadError {
    fn from(error: ArtifactRecordError) -> Self {
        match error {
            ArtifactRecordError::NotFound => Self::NotFound,
            ArtifactRecordError::Malformed => Self::Malformed,
            ArtifactRecordError::Ambiguous => Self::Ambiguous,
            ArtifactRecordError::Unavailable => Self::Store(AgentConfigurationArtifactStoreError::Unavailable),
        }
    }
}

async fn read_unique_record(
    stream: &Stream,
    config: &AgentConfigurationArtifactStoreConfig,
    digest: &VerifiedAgentConfigurationDigest,
) -> Result<ArtifactRecord, ArtifactRecordError> {
    let subject = config.subject(digest);
    let first = match stream.get_first_raw_message_by_subject(&subject, 1).await {
        Ok(message) => message,
        Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => {
            return Err(ArtifactRecordError::NotFound);
        }
        Err(_) => return Err(ArtifactRecordError::Unavailable),
    };
    if first.subject.as_str() != subject || first.payload.len() > MAX_STORED_AGENT_CONFIGURATION_BYTES {
        return Err(ArtifactRecordError::Malformed);
    }
    let next = first.sequence.checked_add(1).ok_or(ArtifactRecordError::Malformed)?;
    match stream.get_first_raw_message_by_subject(&subject, next).await {
        Ok(_) => return Err(ArtifactRecordError::Ambiguous),
        Err(error) if error.kind() == RawMessageErrorKind::NoMessageFound => {}
        Err(_) => return Err(ArtifactRecordError::Unavailable),
    }
    Ok(ArtifactRecord {
        payload: first.payload.to_vec(),
    })
}

fn decode_stored_artifact(
    payload: &[u8],
    expected: &VerifiedAgentConfigurationDigest,
) -> Result<agent::StoredAgentConfiguration, AgentConfigurationArtifactReadError> {
    let artifact = agent::StoredAgentConfiguration::decode_from_slice(payload)
        .map_err(|_| AgentConfigurationArtifactReadError::Malformed)?;
    if artifact.encode_to_vec() != payload {
        return Err(AgentConfigurationArtifactReadError::Malformed);
    }
    if artifact.configuration_bytes.is_empty() || artifact.configuration_bytes.len() > MAX_AGENT_CONFIGURATION_BYTES {
        return Err(AgentConfigurationArtifactReadError::Malformed);
    }
    let declared = artifact
        .configuration_digest
        .as_option()
        .ok_or(AgentConfigurationArtifactReadError::Malformed)?;
    let declared =
        VerifiedAgentConfigurationDigest::parse(declared).ok_or(AgentConfigurationArtifactReadError::Malformed)?;
    if &declared != expected {
        return Err(AgentConfigurationArtifactReadError::DigestMismatch);
    }
    if declared.as_slice() != Sha256::digest(&artifact.configuration_bytes).as_slice() {
        return Err(AgentConfigurationArtifactReadError::DigestMismatch);
    }
    Ok(artifact)
}
