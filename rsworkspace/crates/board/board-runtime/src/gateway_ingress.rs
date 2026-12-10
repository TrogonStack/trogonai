//! Generic gateway ingress runtime and its source extension points.
//!
//! The runtime owns durable consumers, delivery identity, command identity,
//! acknowledgement, retry, and poison handling. Source modules only translate
//! provider payloads and execute their commands through `CommandExecution`.

use std::time::Duration;

use async_nats::HeaderMap;
use board_domain::board::PrincipalId;
use board_domain::gateway_ingress::{
    GatewayIntegration, ProviderLocation, gateway_binding_stream_id, gateway_poison_stream_id,
};
use trogon_decider_runtime::CommandId;
use trogon_nats::{DottedNatsToken, NatsToken};
mod binding_store;
mod constants;
pub mod github;
mod runtime;
pub mod slack;
#[cfg(test)]
mod tests;

pub use board_domain::gateway_ingress::{DEFAULT_GATEWAY_POISON_RETENTION, GatewayPoisonReplayOutcome};
pub use runtime::{GatewayIngress, GatewayIngressHandle, GatewayPoisonReplayer};

/// One gateway stream a Board tenant consumes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GatewayStreamBinding {
    pub integration: GatewayIntegration,
    pub stream_name: String,
    pub subject_prefix: String,
    pub consumer_name: String,
    pub connector_workload_id: PrincipalId,
    pub ack_wait: Duration,
    pub max_deliver: i64,
    pub nak_delay: Duration,
    /// Optional header used when a source does not publish `Nats-Msg-Id`.
    pub delivery_id_header: Option<String>,
    /// How long a poison record stays listed and replayable before it is
    /// pruned. Defaults to [`DEFAULT_GATEWAY_POISON_RETENTION`].
    pub poison_retention: Duration,
}

impl GatewayStreamBinding {
    pub fn validate(&self) -> Result<(), GatewayIngressConfigError> {
        NatsToken::new(&self.stream_name).map_err(|_| GatewayIngressConfigError::InvalidStreamName)?;
        DottedNatsToken::new(&self.subject_prefix).map_err(|_| GatewayIngressConfigError::InvalidSubjectPrefix)?;
        if self.consumer_name.is_empty()
            || self.consumer_name.len() > 64
            || !self
                .consumer_name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(GatewayIngressConfigError::InvalidConsumerName);
        }
        if self.ack_wait < Duration::from_secs(1) {
            return Err(GatewayIngressConfigError::InvalidAckWait);
        }
        if self.max_deliver < 1 {
            return Err(GatewayIngressConfigError::InvalidMaxDeliver);
        }
        if self.nak_delay < Duration::from_millis(100) {
            return Err(GatewayIngressConfigError::InvalidNakDelay);
        }
        if self.poison_retention < MIN_POISON_RETENTION {
            return Err(GatewayIngressConfigError::InvalidPoisonRetention);
        }
        if let Some(header) = &self.delivery_id_header
            && (header.is_empty() || header.len() > 128 || header.chars().any(char::is_control))
        {
            return Err(GatewayIngressConfigError::InvalidDeliveryHeader);
        }
        Ok(())
    }

    pub fn subject_filter(&self) -> String {
        format!("{}.>", self.subject_prefix)
    }
}

/// All gateway streams one Board tenant consumes.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GatewayIngressConfig {
    pub bindings: Vec<GatewayStreamBinding>,
}

impl GatewayIngressConfig {
    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty()
    }

    pub fn validate(&self) -> Result<(), GatewayIngressConfigError> {
        let mut integrations = std::collections::BTreeSet::new();
        let mut streams = std::collections::BTreeSet::new();
        let mut consumers = std::collections::BTreeSet::new();
        for binding in &self.bindings {
            binding.validate()?;
            if !integrations.insert(binding.integration.clone()) {
                return Err(GatewayIngressConfigError::DuplicateIntegration);
            }
            if !streams.insert(binding.stream_name.clone()) {
                return Err(GatewayIngressConfigError::DuplicateStream);
            }
            if !consumers.insert(binding.consumer_name.clone()) {
                return Err(GatewayIngressConfigError::DuplicateConsumer);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum GatewayIngressConfigError {
    #[error("invalid gateway stream name")]
    InvalidStreamName,
    #[error("invalid gateway subject prefix")]
    InvalidSubjectPrefix,
    #[error("invalid gateway consumer name")]
    InvalidConsumerName,
    #[error("gateway ack wait must be at least one second")]
    InvalidAckWait,
    #[error("gateway max deliver must be positive")]
    InvalidMaxDeliver,
    #[error("gateway nak delay must be at least 100ms")]
    InvalidNakDelay,
    #[error("invalid gateway delivery id header")]
    InvalidDeliveryHeader,
    #[error("gateway poison retention must be at least one day")]
    InvalidPoisonRetention,
    #[error("duplicate gateway integration binding")]
    DuplicateIntegration,
    #[error("duplicate gateway stream binding")]
    DuplicateStream,
    #[error("duplicate gateway consumer name")]
    DuplicateConsumer,
}

/// Stable gateway delivery identity, normally the `Nats-Msg-Id` header.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct GatewayDeliveryId(String);

impl GatewayDeliveryId {
    pub fn new(value: impl Into<String>) -> Result<Self, GatewayIngressConfigError> {
        let value = value.into();
        if value.is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
            return Err(GatewayIngressConfigError::InvalidDeliveryHeader);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for GatewayDeliveryId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// One verified gateway delivery handed to a source translator.
#[derive(Clone, Debug)]
pub struct GatewayDelivery {
    pub integration: GatewayIntegration,
    pub delivery_id: GatewayDeliveryId,
    pub subject: String,
    pub headers: HeaderMap,
    pub payload: Vec<u8>,
    pub stream_sequence: u64,
    pub delivery_count: i64,
}

/// A source command plus the provider location whose Board binding authorizes
/// it.
#[derive(Clone, Debug)]
pub struct TranslatedCommand<C> {
    pub location: ProviderLocation,
    pub command: C,
}

impl<C> TranslatedCommand<C> {
    pub fn new(location: ProviderLocation, command: C) -> Self {
        Self { location, command }
    }
}

/// Context for one source command execution.
pub struct GatewayCommandContext<'a> {
    pub store: &'a crate::Store,
    pub caller: &'a crate::access::Caller,
    pub integration: &'a GatewayIntegration,
    pub delivery_id: &'a GatewayDeliveryId,
    pub board: &'a str,
    pub location: &'a ProviderLocation,
    pub command_index: usize,
    pub command_id: CommandId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GatewayFailureKind {
    Retry,
    Poison,
}

/// A translation failure with its retry classification.
#[derive(Debug, thiserror::Error)]
#[error("{kind:?}: {error}")]
pub struct GatewayIngressFailureError {
    kind: GatewayFailureKind,
    #[source]
    error: anyhow::Error,
}

impl GatewayIngressFailureError {
    pub fn retry(error: impl Into<anyhow::Error>) -> Self {
        Self {
            kind: GatewayFailureKind::Retry,
            error: error.into(),
        }
    }

    pub fn poison(error: impl Into<anyhow::Error>) -> Self {
        Self {
            kind: GatewayFailureKind::Poison,
            error: error.into(),
        }
    }

    pub fn kind(&self) -> GatewayFailureKind {
        self.kind
    }

    pub fn error(&self) -> &anyhow::Error {
        &self.error
    }
}

/// Short name used by source modules for a classified ingress failure.
pub type GatewayFailure = GatewayIngressFailureError;

/// A source command failure with its delivery disposition.
#[derive(Debug, thiserror::Error)]
pub enum GatewayCommandError {
    #[error("retry command: {0}")]
    Retry(#[source] anyhow::Error),
    #[error("poison command: {0}")]
    Poison(#[source] anyhow::Error),
    #[error("command already applied")]
    AlreadyApplied,
}

impl GatewayCommandError {
    pub fn retry(error: impl Into<anyhow::Error>) -> Self {
        Self::Retry(error.into())
    }

    pub fn poison(error: impl Into<anyhow::Error>) -> Self {
        Self::Poison(error.into())
    }

    /// Maps a storage failure to `AlreadyApplied` when it is the deterministic
    /// command-id duplicate, and to a retry otherwise.
    pub fn from_anyhow(error: anyhow::Error) -> Self {
        if is_duplicate_event_id(&error) {
            Self::AlreadyApplied
        } else {
            Self::Retry(error)
        }
    }
}

/// Source-specific translation of one gateway delivery into Board commands.
#[async_trait::async_trait]
pub trait GatewayTranslator: Send + Sync {
    type Command: Send + 'static;

    async fn translate(
        &self,
        delivery: &GatewayDelivery,
    ) -> Result<Vec<TranslatedCommand<Self::Command>>, GatewayFailure>;
}

/// Source-specific execution of one translated command. Implementations must
/// call `CommandExecution::with_command_id(context.command_id)` for every
/// Board write.
#[async_trait::async_trait]
pub trait GatewayCommandExecutor<C>: Send + Sync {
    async fn execute(&self, command: C, context: GatewayCommandContext<'_>) -> Result<(), GatewayCommandError>;
}

/// Resolves the connector workload configured for one integration and board.
#[async_trait::async_trait]
pub trait GatewayIdentityResolver: Send + Sync {
    async fn resolve(
        &self,
        binding: &GatewayStreamBinding,
        board: &str,
    ) -> Result<Option<crate::access::Caller>, GatewayFailure>;
}

use constants::{BINDING_NAMESPACE, COMMAND_NAMESPACE, MIN_POISON_RETENTION, POISON_NAMESPACE, REPLAY_NAMESPACE};

fn append_key(key: &mut Vec<u8>, value: &[u8]) {
    key.extend_from_slice(&(value.len() as u64).to_be_bytes());
    key.extend_from_slice(value);
}

fn integration_key(key: &mut Vec<u8>, integration: &GatewayIntegration) {
    append_key(key, integration.source().as_bytes());
    append_key(key, integration.integration_id().as_bytes());
}

fn location_key(key: &mut Vec<u8>, location: &ProviderLocation) {
    match location {
        ProviderLocation::SlackChannel { team_id, channel_id } => {
            append_key(key, b"slack");
            append_key(key, team_id.as_bytes());
            append_key(key, channel_id.as_bytes());
        }
        ProviderLocation::GitHubRepository { repository_id } => {
            append_key(key, b"github");
            append_key(key, &repository_id.to_be_bytes());
        }
    }
}

/// Deterministic command id for one translated command in a delivery.
pub fn gateway_command_id(
    integration: &GatewayIntegration,
    delivery_id: &GatewayDeliveryId,
    command_index: usize,
) -> CommandId {
    let mut key = Vec::new();
    integration_key(&mut key, integration);
    append_key(&mut key, delivery_id.as_str().as_bytes());
    key.extend_from_slice(&(command_index as u64).to_be_bytes());
    CommandId::derive(&COMMAND_NAMESPACE, &key)
}

/// Deterministic id for a binding management command.
pub fn gateway_binding_command_id(
    integration: &GatewayIntegration,
    location: &ProviderLocation,
    action: &str,
    board: &str,
) -> CommandId {
    let mut key = Vec::new();
    integration_key(&mut key, integration);
    location_key(&mut key, location);
    append_key(&mut key, action.as_bytes());
    append_key(&mut key, board.as_bytes());
    CommandId::derive(&BINDING_NAMESPACE, &key)
}

/// Deterministic id for a poison record command. `recorded_at_ms` tells a
/// delivery recorded again, after its earlier record expired, apart from a
/// repeat of the earlier recording.
pub fn gateway_poison_command_id(
    integration: &GatewayIntegration,
    delivery_id: &str,
    recorded_at_ms: u64,
) -> CommandId {
    let mut key = Vec::new();
    integration_key(&mut key, integration);
    append_key(&mut key, delivery_id.as_bytes());
    key.extend_from_slice(&recorded_at_ms.to_be_bytes());
    CommandId::derive(&POISON_NAMESPACE, &key)
}

/// Deterministic command id for one translated command of one poison replay
/// attempt. A retried attempt reuses its ids, so commands it already applied
/// are not applied twice.
pub fn gateway_replay_command_id(
    integration: &GatewayIntegration,
    delivery_id: &GatewayDeliveryId,
    attempt: u64,
    command_index: usize,
) -> CommandId {
    let mut key = Vec::new();
    integration_key(&mut key, integration);
    append_key(&mut key, delivery_id.as_str().as_bytes());
    key.extend_from_slice(&attempt.to_be_bytes());
    key.extend_from_slice(&(command_index as u64).to_be_bytes());
    CommandId::derive(&REPLAY_NAMESPACE, &key)
}

/// Deterministic id for an action on one poison record. `recorded_at_ms`
/// names the record, so an action on a delivery recorded again after its
/// earlier record expired is not mistaken for a repeat of an action on that
/// earlier record.
pub fn gateway_poison_action_command_id(
    integration: &GatewayIntegration,
    delivery_id: &str,
    recorded_at_ms: u64,
    action: &str,
    attempt: u64,
) -> CommandId {
    let mut key = Vec::new();
    integration_key(&mut key, integration);
    append_key(&mut key, delivery_id.as_bytes());
    key.extend_from_slice(&recorded_at_ms.to_be_bytes());
    append_key(&mut key, action.as_bytes());
    key.extend_from_slice(&attempt.to_be_bytes());
    CommandId::derive(&POISON_NAMESPACE, &key)
}

/// Whether an error chain contains the deterministic event-id duplicate
/// returned by the JetStream decider store.
pub fn is_duplicate_event_id(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<trogon_decider_nats::PublishStreamError>(),
            Some(trogon_decider_nats::PublishStreamError::DuplicateEventId)
        )
    })
}

/// Stream id of a provider-location binding. Re-exported for source modules.
pub fn binding_stream_id(integration: &GatewayIntegration, location: &ProviderLocation) -> String {
    gateway_binding_stream_id(integration, location)
}

/// Stream id of an integration's poison record. Re-exported for source
/// modules.
pub fn poison_stream_id(integration: &GatewayIntegration) -> String {
    gateway_poison_stream_id(integration)
}
