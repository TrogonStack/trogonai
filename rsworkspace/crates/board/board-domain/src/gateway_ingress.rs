//! Gateway ingress bindings and durable poison records.
//!
//! A tenant deployment consumes configured gateway streams. Board state maps
//! a provider location to a board, while the gateway remains responsible only
//! for verified durable delivery.

use sha2::{Digest, Sha256};
use trogon_decider::{Decider, Decision, Evolve, WritePrecondition};
use trogon_decider_runtime::{
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName,
};
use trogonai_proto::board::gateway_ingress::{GatewayBindingEventCase, GatewayIngressEventCase, state_v1, v1};

pub use trogonai_proto::board::gateway_ingress::{
    GatewayBindingEventPayloadError, GatewayBindingStateSnapshotPayloadError, GatewayIngressEventPayloadError,
    GatewayIngressStateSnapshotPayloadError,
};
pub use v1::{GatewayBindingEvent, GatewayIngressEvent, ProviderIntegration as ProtoProviderIntegration};

mod constants;
pub use constants::{GATEWAY_BINDING_STREAM_PREFIX, GATEWAY_INGRESS_SUBJECT_SCOPE, GATEWAY_POISON_STREAM_PREFIX};

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum GatewayIngressError {
    #[error("invalid gateway integration")]
    InvalidIntegration,
    #[error("invalid provider location")]
    InvalidLocation,
    #[error("invalid board id")]
    InvalidBoard,
    #[error("the provider location is already bound")]
    AlreadyBound,
    #[error("the provider location is not bound")]
    NotBound,
    #[error("the provider location is bound to another board")]
    WrongBoard,
    #[error("the gateway stream id does not match the integration and location")]
    StreamMismatch,
    #[error("the gateway poison delivery is already recorded")]
    AlreadyRecorded,
    #[error("invalid gateway ingress event")]
    InvalidEvent,
}

fn valid_token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'.' | b'*' | b'>'))
}

fn valid_provider_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
}

fn hash_field(hasher: &mut Sha256, value: &[u8]) {
    hasher.update((value.len() as u64).to_be_bytes());
    hasher.update(value);
}

fn integration_hash(hasher: &mut Sha256, integration: &GatewayIntegration) {
    hash_field(hasher, integration.source().as_bytes());
    hash_field(hasher, integration.integration_id().as_bytes());
}

fn location_hash(hasher: &mut Sha256, location: &ProviderLocation) {
    match location {
        ProviderLocation::SlackChannel { team_id, channel_id } => {
            hash_field(hasher, b"slack");
            hash_field(hasher, team_id.as_bytes());
            hash_field(hasher, channel_id.as_bytes());
        }
        ProviderLocation::GitHubRepository { repository_id } => {
            hash_field(hasher, b"github");
            hash_field(hasher, &repository_id.to_be_bytes());
        }
    }
}

/// Identifies one configured gateway integration within a tenant.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct GatewayIntegration {
    source: String,
    integration_id: String,
}

impl GatewayIntegration {
    pub fn new(source: impl Into<String>, integration_id: impl Into<String>) -> Result<Self, GatewayIngressError> {
        let source = source.into();
        let integration_id = integration_id.into();
        if !valid_token(&source, 64) || !valid_token(&integration_id, 128) {
            return Err(GatewayIngressError::InvalidIntegration);
        }
        Ok(Self { source, integration_id })
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn integration_id(&self) -> &str {
        &self.integration_id
    }
}

impl std::fmt::Display for GatewayIntegration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.source, self.integration_id)
    }
}

impl TryFrom<&v1::ProviderIntegration> for GatewayIntegration {
    type Error = GatewayIngressError;

    fn try_from(value: &v1::ProviderIntegration) -> Result<Self, Self::Error> {
        Self::new(value.source.clone(), value.integration_id.clone())
    }
}

impl From<&GatewayIntegration> for v1::ProviderIntegration {
    fn from(value: &GatewayIntegration) -> Self {
        Self {
            source: value.source.clone(),
            integration_id: value.integration_id.clone(),
        }
    }
}

/// A provider-owned location that can be bound to one Board.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ProviderLocation {
    SlackChannel { team_id: String, channel_id: String },
    GitHubRepository { repository_id: u64 },
}

impl ProviderLocation {
    pub fn slack_channel(
        team_id: impl Into<String>,
        channel_id: impl Into<String>,
    ) -> Result<Self, GatewayIngressError> {
        let team_id = team_id.into();
        let channel_id = channel_id.into();
        if !valid_provider_id(&team_id) || !valid_provider_id(&channel_id) {
            return Err(GatewayIngressError::InvalidLocation);
        }
        Ok(Self::SlackChannel { team_id, channel_id })
    }

    pub fn github_repository(repository_id: u64) -> Result<Self, GatewayIngressError> {
        if repository_id == 0 {
            return Err(GatewayIngressError::InvalidLocation);
        }
        Ok(Self::GitHubRepository { repository_id })
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::SlackChannel { .. } => "slack_channel",
            Self::GitHubRepository { .. } => "github_repository",
        }
    }
}

impl TryFrom<&v1::ProviderLocation> for ProviderLocation {
    type Error = GatewayIngressError;

    fn try_from(value: &v1::ProviderLocation) -> Result<Self, Self::Error> {
        match value.location.as_ref() {
            Some(v1::__buffa::oneof::provider_location::Location::SlackChannel(location)) => {
                Self::slack_channel(location.team_id.clone(), location.channel_id.clone())
            }
            Some(v1::__buffa::oneof::provider_location::Location::GithubRepository(location)) => {
                Self::github_repository(location.repository_id)
            }
            None => Err(GatewayIngressError::InvalidLocation),
        }
    }
}

impl From<&ProviderLocation> for v1::ProviderLocation {
    fn from(value: &ProviderLocation) -> Self {
        let location = match value {
            ProviderLocation::SlackChannel { team_id, channel_id } => {
                v1::__buffa::oneof::provider_location::Location::SlackChannel(Box::new(v1::SlackChannelLocation {
                    team_id: team_id.clone(),
                    channel_id: channel_id.clone(),
                }))
            }
            ProviderLocation::GitHubRepository { repository_id } => {
                v1::__buffa::oneof::provider_location::Location::GithubRepository(Box::new(
                    v1::GitHubRepositoryLocation {
                        repository_id: *repository_id,
                    },
                ))
            }
        };
        Self {
            location: Some(location),
        }
    }
}

/// A provider location's current Board destination.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GatewayBinding {
    integration: GatewayIntegration,
    location: ProviderLocation,
    board_id: String,
}

impl GatewayBinding {
    pub fn new(
        integration: GatewayIntegration,
        location: ProviderLocation,
        board_id: impl Into<String>,
    ) -> Result<Self, GatewayIngressError> {
        let board_id = board_id.into();
        if board_id.trim().is_empty() {
            return Err(GatewayIngressError::InvalidBoard);
        }
        Ok(Self {
            integration,
            location,
            board_id,
        })
    }

    pub fn integration(&self) -> &GatewayIntegration {
        &self.integration
    }

    pub fn location(&self) -> &ProviderLocation {
        &self.location
    }

    pub fn board_id(&self) -> &str {
        &self.board_id
    }
}

/// Stream id of one provider location's binding aggregate.
pub fn gateway_binding_stream_id(integration: &GatewayIntegration, location: &ProviderLocation) -> String {
    let mut hasher = Sha256::new();
    hash_field(&mut hasher, b"board-gateway-binding-v1");
    integration_hash(&mut hasher, integration);
    location_hash(&mut hasher, location);
    format!("{GATEWAY_BINDING_STREAM_PREFIX}{}", hex::encode(hasher.finalize()))
}

/// Stream id of one integration's poison record aggregate.
pub fn gateway_poison_stream_id(integration: &GatewayIntegration) -> String {
    let mut hasher = Sha256::new();
    hash_field(&mut hasher, b"board-gateway-poison-v1");
    integration_hash(&mut hasher, integration);
    format!("{GATEWAY_POISON_STREAM_PREFIX}{}", hex::encode(hasher.finalize()))
}

fn valid_stream_id(value: &str, prefix: &str) -> bool {
    value
        .strip_prefix(prefix)
        .is_some_and(|digest| digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// Whether `value` is a binding stream id in this module's namespace.
pub fn valid_binding_stream_id(value: &str) -> bool {
    valid_stream_id(value, GATEWAY_BINDING_STREAM_PREFIX)
}

/// Whether `value` is a poison stream id in this module's namespace.
pub fn valid_poison_stream_id(value: &str) -> bool {
    valid_stream_id(value, GATEWAY_POISON_STREAM_PREFIX)
}

/// Rebuildable state of one provider location's binding.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GatewayBindingState(pub state_v1::GatewayBindingStateSnapshot);

impl GatewayBindingState {
    pub fn binding(&self) -> Result<Option<GatewayBinding>, GatewayIngressError> {
        if self.0.board_id.is_empty() {
            return Ok(None);
        }
        let integration = self
            .0
            .integration
            .as_option()
            .ok_or(GatewayIngressError::InvalidEvent)?
            .try_into()?;
        let location = self
            .0
            .location
            .as_option()
            .ok_or(GatewayIngressError::InvalidEvent)?
            .try_into()?;
        GatewayBinding::new(integration, location, self.0.board_id.clone()).map(Some)
    }

    pub fn matches(
        &self,
        integration: &GatewayIntegration,
        location: &ProviderLocation,
    ) -> Result<bool, GatewayIngressError> {
        if self.0.integration.as_option().is_none() && self.0.location.as_option().is_none() {
            return Ok(true);
        }
        let stored_integration: GatewayIntegration = self
            .0
            .integration
            .as_option()
            .ok_or(GatewayIngressError::InvalidEvent)?
            .try_into()?;
        let stored_location: ProviderLocation = self
            .0
            .location
            .as_option()
            .ok_or(GatewayIngressError::InvalidEvent)?
            .try_into()?;
        Ok(&stored_integration == integration && &stored_location == location)
    }
}

impl From<state_v1::GatewayBindingStateSnapshot> for GatewayBindingState {
    fn from(value: state_v1::GatewayBindingStateSnapshot) -> Self {
        Self(value)
    }
}

impl From<GatewayBindingState> for state_v1::GatewayBindingStateSnapshot {
    fn from(value: GatewayBindingState) -> Self {
        value.0
    }
}

impl AsRef<Self> for GatewayBindingState {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl trogon_decider::StateSnapshot for GatewayBindingState {
    type Payload = Self;
}

impl SnapshotPayloadEncode for GatewayBindingState {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        SnapshotPayloadEncode::encode(&self.0)
    }
}

impl SnapshotPayloadDecode for GatewayBindingState {
    type Error = GatewayBindingStateSnapshotPayloadError;

    fn decode(data: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        <state_v1::GatewayBindingStateSnapshot as SnapshotPayloadDecode>::decode(data).map(Self)
    }
}

impl SnapshotType for GatewayBindingState {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        state_v1::GatewayBindingStateSnapshot::snapshot_type()
    }
}

impl Evolve<GatewayBindingEvent> for GatewayBindingState {
    type Error = GatewayIngressError;

    fn evolve(mut self, event: &GatewayBindingEvent) -> Result<Self, Self::Error> {
        match event.event.as_ref() {
            Some(GatewayBindingEventCase::LocationBound(bound)) => {
                if !self.0.board_id.is_empty() {
                    return Err(GatewayIngressError::AlreadyBound);
                }
                if bound.board_id.trim().is_empty() {
                    return Err(GatewayIngressError::InvalidBoard);
                }
                let integration = bound.integration.as_option().ok_or(GatewayIngressError::InvalidEvent)?;
                let location = bound.location.as_option().ok_or(GatewayIngressError::InvalidEvent)?;
                GatewayIntegration::try_from(integration)?;
                ProviderLocation::try_from(location)?;
                self.0 = state_v1::GatewayBindingStateSnapshot {
                    integration: bound.integration.clone(),
                    location: bound.location.clone(),
                    board_id: bound.board_id.clone(),
                };
                Ok(self)
            }
            Some(GatewayBindingEventCase::LocationUnbound(unbound)) => {
                if self.0.board_id.is_empty() {
                    return Err(GatewayIngressError::NotBound);
                }
                if unbound.board_id != self.0.board_id {
                    return Err(GatewayIngressError::WrongBoard);
                }
                let integration = unbound
                    .integration
                    .as_option()
                    .ok_or(GatewayIngressError::InvalidEvent)?;
                let location = unbound.location.as_option().ok_or(GatewayIngressError::InvalidEvent)?;
                if !self.matches(&integration.try_into()?, &location.try_into()?)? {
                    return Err(GatewayIngressError::StreamMismatch);
                }
                self.0.board_id.clear();
                Ok(self)
            }
            None => Err(GatewayIngressError::InvalidEvent),
        }
    }
}

/// Binds one provider location to a Board.
#[derive(Clone, Debug)]
pub struct BindGatewayLocation {
    pub stream_id: String,
    pub integration: GatewayIntegration,
    pub location: ProviderLocation,
    pub board_id: String,
}

impl BindGatewayLocation {
    pub fn new(integration: GatewayIntegration, location: ProviderLocation, board_id: impl Into<String>) -> Self {
        let stream_id = gateway_binding_stream_id(&integration, &location);
        Self {
            stream_id,
            integration,
            location,
            board_id: board_id.into(),
        }
    }
}

impl Decider for BindGatewayLocation {
    type StreamId = str;
    type State = GatewayBindingState;
    type Event = GatewayBindingEvent;
    type DecideError = GatewayIngressError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.stream_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if command.board_id.trim().is_empty() {
            return Err(GatewayIngressError::InvalidBoard);
        }
        if command.stream_id != gateway_binding_stream_id(&command.integration, &command.location) {
            return Err(GatewayIngressError::StreamMismatch);
        }
        if !state.matches(&command.integration, &command.location)? {
            return Err(GatewayIngressError::StreamMismatch);
        }
        if !state.0.board_id.is_empty() {
            return Err(GatewayIngressError::AlreadyBound);
        }
        Ok(Decision::event(GatewayBindingEvent {
            event: Some(GatewayBindingEventCase::LocationBound(Box::new(
                v1::GatewayLocationBound {
                    integration: v1::ProviderIntegration::from(&command.integration).into(),
                    location: v1::ProviderLocation::from(&command.location).into(),
                    board_id: command.board_id.clone(),
                },
            ))),
        }))
    }
}

/// Removes a provider location's Board binding.
#[derive(Clone, Debug)]
pub struct UnbindGatewayLocation {
    pub stream_id: String,
    pub integration: GatewayIntegration,
    pub location: ProviderLocation,
    pub board_id: String,
}

impl UnbindGatewayLocation {
    pub fn new(integration: GatewayIntegration, location: ProviderLocation, board_id: impl Into<String>) -> Self {
        let stream_id = gateway_binding_stream_id(&integration, &location);
        Self {
            stream_id,
            integration,
            location,
            board_id: board_id.into(),
        }
    }
}

impl Decider for UnbindGatewayLocation {
    type StreamId = str;
    type State = GatewayBindingState;
    type Event = GatewayBindingEvent;
    type DecideError = GatewayIngressError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.stream_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if command.stream_id != gateway_binding_stream_id(&command.integration, &command.location) {
            return Err(GatewayIngressError::StreamMismatch);
        }
        if state.0.board_id.is_empty() {
            return Err(GatewayIngressError::NotBound);
        }
        if command.board_id != state.0.board_id {
            return Err(GatewayIngressError::WrongBoard);
        }
        if !state.matches(&command.integration, &command.location)? {
            return Err(GatewayIngressError::StreamMismatch);
        }
        Ok(Decision::event(GatewayBindingEvent {
            event: Some(GatewayBindingEventCase::LocationUnbound(Box::new(
                v1::GatewayLocationUnbound {
                    integration: v1::ProviderIntegration::from(&command.integration).into(),
                    location: v1::ProviderLocation::from(&command.location).into(),
                    board_id: command.board_id.clone(),
                },
            ))),
        }))
    }
}

/// Rebuildable state of one integration's poison records.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GatewayIngressState(pub state_v1::GatewayIngressStateSnapshot);

impl GatewayIngressState {
    pub fn records(&self) -> &[state_v1::GatewayPoisonRecord] {
        &self.0.poison_records
    }

    pub fn is_recorded(&self, delivery_id: &str) -> bool {
        self.0
            .poison_records
            .iter()
            .any(|record| record.delivery_id == delivery_id)
    }
}

impl From<state_v1::GatewayIngressStateSnapshot> for GatewayIngressState {
    fn from(value: state_v1::GatewayIngressStateSnapshot) -> Self {
        Self(value)
    }
}

impl From<GatewayIngressState> for state_v1::GatewayIngressStateSnapshot {
    fn from(value: GatewayIngressState) -> Self {
        value.0
    }
}

impl AsRef<Self> for GatewayIngressState {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl trogon_decider::StateSnapshot for GatewayIngressState {
    type Payload = Self;
}

impl SnapshotPayloadEncode for GatewayIngressState {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        SnapshotPayloadEncode::encode(&self.0)
    }
}

impl SnapshotPayloadDecode for GatewayIngressState {
    type Error = GatewayIngressStateSnapshotPayloadError;

    fn decode(data: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        <state_v1::GatewayIngressStateSnapshot as SnapshotPayloadDecode>::decode(data).map(Self)
    }
}

impl SnapshotType for GatewayIngressState {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        state_v1::GatewayIngressStateSnapshot::snapshot_type()
    }
}

impl Evolve<GatewayIngressEvent> for GatewayIngressState {
    type Error = GatewayIngressError;

    fn evolve(mut self, event: &GatewayIngressEvent) -> Result<Self, Self::Error> {
        match event.event.as_ref() {
            Some(GatewayIngressEventCase::PoisonRecorded(record)) => {
                let integration = record
                    .integration
                    .as_option()
                    .ok_or(GatewayIngressError::InvalidEvent)?;
                if record.delivery_id.trim().is_empty() || record.payload_sha256.trim().is_empty() {
                    return Err(GatewayIngressError::InvalidEvent);
                }
                if self.is_recorded(&record.delivery_id) {
                    return Err(GatewayIngressError::AlreadyRecorded);
                }
                if let Some(existing) = self.0.integration.as_option()
                    && existing != integration
                {
                    return Err(GatewayIngressError::StreamMismatch);
                }
                self.0.integration = record.integration.clone();
                self.0.poison_records.push(state_v1::GatewayPoisonRecord {
                    delivery_id: record.delivery_id.clone(),
                    subject: record.subject.clone(),
                    reason: record.reason.clone(),
                    payload_sha256: record.payload_sha256.clone(),
                });
                Ok(self)
            }
            None => Err(GatewayIngressError::InvalidEvent),
        }
    }
}

/// Records one poison gateway delivery.
#[derive(Clone, Debug)]
pub struct RecordGatewayPoison {
    pub stream_id: String,
    pub integration: GatewayIntegration,
    pub delivery_id: String,
    pub subject: String,
    pub reason: String,
    pub payload_sha256: String,
}

impl RecordGatewayPoison {
    pub fn new(
        integration: GatewayIntegration,
        delivery_id: impl Into<String>,
        subject: impl Into<String>,
        reason: impl Into<String>,
        payload_sha256: impl Into<String>,
    ) -> Self {
        let stream_id = gateway_poison_stream_id(&integration);
        Self {
            stream_id,
            integration,
            delivery_id: delivery_id.into(),
            subject: subject.into(),
            reason: reason.into(),
            payload_sha256: payload_sha256.into(),
        }
    }
}

impl Decider for RecordGatewayPoison {
    type StreamId = str;
    type State = GatewayIngressState;
    type Event = GatewayIngressEvent;
    type DecideError = GatewayIngressError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.stream_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if command.delivery_id.trim().is_empty() || command.payload_sha256.trim().is_empty() {
            return Err(GatewayIngressError::InvalidEvent);
        }
        if command.stream_id != gateway_poison_stream_id(&command.integration) {
            return Err(GatewayIngressError::StreamMismatch);
        }
        if state.is_recorded(&command.delivery_id) {
            return Err(GatewayIngressError::AlreadyRecorded);
        }
        if let Some(existing) = state.0.integration.as_option() {
            let existing = GatewayIntegration::try_from(existing)?;
            if existing != command.integration {
                return Err(GatewayIngressError::StreamMismatch);
            }
        }
        Ok(Decision::event(GatewayIngressEvent {
            event: Some(GatewayIngressEventCase::PoisonRecorded(Box::new(
                v1::GatewayPoisonRecorded {
                    integration: v1::ProviderIntegration::from(&command.integration).into(),
                    delivery_id: command.delivery_id.clone(),
                    subject: command.subject.clone(),
                    reason: command.reason.clone(),
                    payload_sha256: command.payload_sha256.clone(),
                },
            ))),
        }))
    }
}

#[cfg(test)]
mod tests;
