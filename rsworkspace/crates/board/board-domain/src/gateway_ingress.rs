//! Gateway ingress bindings and durable poison records.
//!
//! A tenant deployment consumes configured gateway streams. Board state maps
//! a provider location to a board, while the gateway remains responsible only
//! for verified durable delivery.

use std::time::Duration;

use sha2::{Digest, Sha256};
use trogon_decider::{Active, Decider, Decision, Events, Evolve, Terminal, TerminalCheck, WritePrecondition};
use trogon_decider_runtime::{
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName,
};
use trogonai_board_coordination_proto::gateway_ingress::{
    GatewayBindingEventCase, GatewayIngressEventCase, state_v1, v1,
};

pub use trogonai_board_coordination_proto::gateway_ingress::{
    GatewayBindingEventPayloadError, GatewayBindingStateSnapshotPayloadError, GatewayIngressEventPayloadError,
    GatewayIngressStateSnapshotPayloadError,
};
pub use v1::{GatewayBindingEvent, GatewayIngressEvent, ProviderIntegration as ProtoProviderIntegration};

mod constants;
pub use constants::{
    DEFAULT_GATEWAY_POISON_RETENTION, GATEWAY_BINDING_STREAM_PREFIX, GATEWAY_INGRESS_SUBJECT_SCOPE,
    GATEWAY_POISON_STREAM_PREFIX, MAX_GATEWAY_POISON_EXPIRIES_PER_DECISION, MAX_RETAINED_POISON_PAYLOAD_BYTES,
};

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
    #[error("the gateway poison record does not exist")]
    NotRecorded,
    #[error("the gateway poison record is already resolved")]
    AlreadyResolved,
    #[error("the gateway poison record's retention has elapsed")]
    Expired,
    #[error("the gateway poison record does not keep enough of the delivery to replay it")]
    NotReplayable,
    #[error("another replay of the gateway poison record settled first")]
    ReplayAttemptConflict,
    #[error("no gateway poison record has expired")]
    NothingExpired,
    #[error("the gateway poison record's event position is already noted")]
    AlreadyLocated,
    #[error("the event that kept the gateway poison delivery is no longer in the store")]
    RecordedEventMissing,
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

impl std::fmt::Display for ProviderLocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SlackChannel { team_id, channel_id } => write!(f, "slack channel {team_id}/{channel_id}"),
            Self::GitHubRepository { repository_id } => write!(f, "github repository {repository_id}"),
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

#[derive(Debug, thiserror::Error)]
pub enum GatewaySnapshotDecodeError {
    #[error(transparent)]
    Binding(#[from] GatewayBindingStateSnapshotPayloadError),
    #[error(transparent)]
    Ingress(#[from] GatewayIngressStateSnapshotPayloadError),
    #[error(transparent)]
    Domain(#[from] GatewayIngressError),
}

/// Rebuildable state of one provider location's binding.
#[derive(Clone, Debug, Default, PartialEq)]
#[repr(transparent)]
pub struct GatewayBindingState(state_v1::GatewayBindingStateSnapshot);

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

    pub fn matches(&self, integration: &GatewayIntegration, location: &ProviderLocation) -> bool {
        self.matches_location(&integration.into(), &location.into())
    }

    fn matches_location(&self, integration: &v1::ProviderIntegration, location: &v1::ProviderLocation) -> bool {
        !self.0.integration.is_set()
            || (self.0.integration.as_option() == Some(integration) && self.0.location.as_option() == Some(location))
    }
}

impl TryFrom<state_v1::GatewayBindingStateSnapshot> for GatewayBindingState {
    type Error = GatewayIngressError;

    fn try_from(value: state_v1::GatewayBindingStateSnapshot) -> Result<Self, Self::Error> {
        match (value.integration.as_option(), value.location.as_option()) {
            (None, None) if value.board_id.is_empty() => {}
            (Some(integration), Some(location)) => {
                GatewayIntegration::try_from(integration)?;
                ProviderLocation::try_from(location)?;
                if !value.board_id.is_empty() && value.board_id.trim().is_empty() {
                    return Err(GatewayIngressError::InvalidBoard);
                }
            }
            _ => return Err(GatewayIngressError::InvalidEvent),
        }
        Ok(Self(value))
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
    type Error = GatewaySnapshotDecodeError;

    fn decode(data: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Ok(Self::try_from(
            <state_v1::GatewayBindingStateSnapshot as SnapshotPayloadDecode>::decode(data)?,
        )?)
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

    fn evolve(self, event: &GatewayBindingEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        match event.event.as_ref() {
            Some(GatewayBindingEventCase::LocationBound(bound)) => {
                if !state.0.board_id.is_empty() {
                    return Err(GatewayIngressError::AlreadyBound);
                }
                if bound.board_id.trim().is_empty() {
                    return Err(GatewayIngressError::InvalidBoard);
                }
                let integration = bound.integration.as_option().ok_or(GatewayIngressError::InvalidEvent)?;
                let location = bound.location.as_option().ok_or(GatewayIngressError::InvalidEvent)?;
                if !state.matches_location(integration, location) {
                    return Err(GatewayIngressError::StreamMismatch);
                }
                Self::try_from(state_v1::GatewayBindingStateSnapshot {
                    integration: bound.integration.clone(),
                    location: bound.location.clone(),
                    board_id: bound.board_id.clone(),
                })
            }
            Some(GatewayBindingEventCase::LocationUnbound(unbound)) => {
                if state.0.board_id.is_empty() {
                    return Err(GatewayIngressError::NotBound);
                }
                if unbound.board_id != state.0.board_id {
                    return Err(GatewayIngressError::WrongBoard);
                }
                let integration = unbound
                    .integration
                    .as_option()
                    .ok_or(GatewayIngressError::InvalidEvent)?;
                let location = unbound.location.as_option().ok_or(GatewayIngressError::InvalidEvent)?;
                if !state.matches_location(integration, location) {
                    return Err(GatewayIngressError::StreamMismatch);
                }
                state.0.board_id.clear();
                Ok(state)
            }
            None => Err(GatewayIngressError::InvalidEvent),
        }
    }
}

impl Terminal for GatewayBindingState {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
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

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if command.board_id.trim().is_empty() {
            return Err(GatewayIngressError::InvalidBoard);
        }
        if command.stream_id != gateway_binding_stream_id(&command.integration, &command.location) {
            return Err(GatewayIngressError::StreamMismatch);
        }
        let integration = v1::ProviderIntegration::from(&command.integration);
        let location = v1::ProviderLocation::from(&command.location);
        if !state.matches_location(&integration, &location) {
            return Err(GatewayIngressError::StreamMismatch);
        }
        if !state.0.board_id.is_empty() {
            return Err(GatewayIngressError::AlreadyBound);
        }
        Ok(Decision::event(GatewayBindingEvent {
            event: Some(GatewayBindingEventCase::LocationBound(Box::new(
                v1::GatewayLocationBound {
                    integration: integration.into(),
                    location: location.into(),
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

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if command.stream_id != gateway_binding_stream_id(&command.integration, &command.location) {
            return Err(GatewayIngressError::StreamMismatch);
        }
        if state.0.board_id.is_empty() {
            return Err(GatewayIngressError::NotBound);
        }
        if command.board_id != state.0.board_id {
            return Err(GatewayIngressError::WrongBoard);
        }
        let integration = v1::ProviderIntegration::from(&command.integration);
        let location = v1::ProviderLocation::from(&command.location);
        if !state.matches_location(&integration, &location) {
            return Err(GatewayIngressError::StreamMismatch);
        }
        Ok(Decision::event(GatewayBindingEvent {
            event: Some(GatewayBindingEventCase::LocationUnbound(Box::new(
                v1::GatewayLocationUnbound {
                    integration: integration.into(),
                    location: location.into(),
                    board_id: command.board_id.clone(),
                },
            ))),
        }))
    }
}

/// Rebuildable state of one integration's poison records.
#[derive(Clone, Debug, Default, PartialEq)]
#[repr(transparent)]
pub struct GatewayIngressState(state_v1::GatewayIngressStateSnapshot);

impl GatewayIngressState {
    pub fn records(&self) -> &[state_v1::GatewayPoisonRecord] {
        &self.0.poison_records
    }

    pub fn record(&self, delivery_id: &str) -> Option<&state_v1::GatewayPoisonRecord> {
        self.0
            .poison_records
            .iter()
            .find(|record| record.delivery_id == delivery_id)
    }

    fn record_mut(&mut self, delivery_id: &str) -> Result<&mut state_v1::GatewayPoisonRecord, GatewayIngressError> {
        self.0
            .poison_records
            .iter_mut()
            .find(|record| record.delivery_id == delivery_id)
            .ok_or(GatewayIngressError::NotRecorded)
    }

    pub fn is_recorded(&self, delivery_id: &str) -> bool {
        self.record(delivery_id).is_some()
    }

    /// Records whose retention has not elapsed at `now_ms`, resolved or not.
    pub fn retained_records(&self, now_ms: u64) -> impl Iterator<Item = &state_v1::GatewayPoisonRecord> {
        self.0
            .poison_records
            .iter()
            .filter(move |record| !poison_record_expired(record, now_ms))
    }

    /// Delivery ids whose retention has elapsed at `now_ms`, at most `limit`
    /// of them. `first` comes first when it has expired, whatever the limit,
    /// so a delivery recorded again always prunes its own earlier record.
    pub fn expired_delivery_ids(&self, now_ms: u64, first: Option<&str>, limit: usize) -> Vec<String> {
        let first = first.filter(|id| {
            self.record(id)
                .is_some_and(|record| poison_record_expired(record, now_ms))
        });
        let rest = self
            .0
            .poison_records
            .iter()
            .filter(|record| poison_record_expired(record, now_ms) && Some(record.delivery_id.as_str()) != first)
            .map(|record| record.delivery_id.clone());
        first
            .map(str::to_owned)
            .into_iter()
            .chain(rest)
            .take(limit.max(usize::from(first.is_some())))
            .collect()
    }

    /// Refuses an action that names the record of `delivery_id` written at
    /// `recorded_at_ms` when the delivery has since been recorded again: the
    /// record the action names is gone.
    fn check_named_record(&self, delivery_id: &str, recorded_at_ms: u64) -> Result<(), GatewayIngressError> {
        match self.record(delivery_id) {
            Some(record) if record.recorded_at_ms != recorded_at_ms => Err(GatewayIngressError::NotRecorded),
            _ => Ok(()),
        }
    }

    /// The open record of `delivery_id`.
    fn open_record(
        &self,
        delivery_id: &str,
        now_ms: u64,
    ) -> Result<&state_v1::GatewayPoisonRecord, GatewayIngressError> {
        let record = self.record(delivery_id).ok_or(GatewayIngressError::NotRecorded)?;
        if poison_record_expired(record, now_ms) {
            return Err(GatewayIngressError::Expired);
        }
        if poison_record_resolved(record) {
            return Err(GatewayIngressError::AlreadyResolved);
        }
        Ok(record)
    }

    fn check_integration(&self, integration: &GatewayIntegration) -> Result<(), GatewayIngressError> {
        if let Some(existing) = self.0.integration.as_option()
            && (existing.source != integration.source() || existing.integration_id != integration.integration_id())
        {
            return Err(GatewayIngressError::StreamMismatch);
        }
        Ok(())
    }
}

/// Whether a record's retention has elapsed. Records written before
/// retention existed carry no expiry and are kept until dismissed.
pub fn poison_record_expired(record: &state_v1::GatewayPoisonRecord, now_ms: u64) -> bool {
    record.expires_at_ms != 0 && record.expires_at_ms <= now_ms
}

/// Whether an operator has dismissed or successfully replayed a record.
pub fn poison_record_resolved(record: &state_v1::GatewayPoisonRecord) -> bool {
    record.resolution.as_known() != Some(state_v1::GatewayPoisonResolution::GATEWAY_POISON_RESOLUTION_UNSPECIFIED)
}

/// Whether a record carries enough of the original delivery to replay it.
pub fn poison_record_replayable(record: &state_v1::GatewayPoisonRecord) -> bool {
    record.payload_retained || record.stream_sequence != 0
}

impl TryFrom<state_v1::GatewayIngressStateSnapshot> for GatewayIngressState {
    type Error = GatewayIngressError;

    fn try_from(value: state_v1::GatewayIngressStateSnapshot) -> Result<Self, Self::Error> {
        if let Some(integration) = value.integration.as_option() {
            GatewayIntegration::try_from(integration)?;
        } else if !value.poison_records.is_empty() {
            return Err(GatewayIngressError::InvalidEvent);
        }
        let mut ids = std::collections::BTreeSet::new();
        for record in &value.poison_records {
            if record.delivery_id.trim().is_empty()
                || record.payload_sha256.trim().is_empty()
                || record.resolution.as_known().is_none()
            {
                return Err(GatewayIngressError::InvalidEvent);
            }
            if !ids.insert(&record.delivery_id) {
                return Err(GatewayIngressError::AlreadyRecorded);
            }
        }
        Ok(Self(value))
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
    type Error = GatewaySnapshotDecodeError;

    fn decode(data: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Ok(Self::try_from(
            <state_v1::GatewayIngressStateSnapshot as SnapshotPayloadDecode>::decode(data)?,
        )?)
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

    fn evolve(self, event: &GatewayIngressEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        match event.event.as_ref() {
            Some(GatewayIngressEventCase::PoisonRecorded(record)) => {
                let integration = record
                    .integration
                    .as_option()
                    .ok_or(GatewayIngressError::InvalidEvent)?;
                GatewayIntegration::try_from(integration)?;
                if record.delivery_id.trim().is_empty() || record.payload_sha256.trim().is_empty() {
                    return Err(GatewayIngressError::InvalidEvent);
                }
                if state.is_recorded(&record.delivery_id) {
                    return Err(GatewayIngressError::AlreadyRecorded);
                }
                if let Some(existing) = state.0.integration.as_option()
                    && existing != integration
                {
                    return Err(GatewayIngressError::StreamMismatch);
                }
                state.0.integration = record.integration.clone();
                state.0.poison_records.push(state_v1::GatewayPoisonRecord {
                    delivery_id: record.delivery_id.clone(),
                    subject: record.subject.clone(),
                    reason: record.reason.clone(),
                    payload_sha256: record.payload_sha256.clone(),
                    recorded_at_ms: record.recorded_at_ms,
                    expires_at_ms: record.expires_at_ms,
                    stream_sequence: record.stream_sequence,
                    payload_retained: record.payload_retained,
                    ..Default::default()
                });
                Ok(state)
            }
            Some(GatewayIngressEventCase::PoisonDismissed(dismissed)) => {
                let record = state.record_mut(&dismissed.delivery_id)?;
                check_recorded_at(record, dismissed.recorded_at_ms)?;
                if poison_record_resolved(record) {
                    return Err(GatewayIngressError::AlreadyResolved);
                }
                record.resolution = state_v1::GatewayPoisonResolution::GATEWAY_POISON_RESOLUTION_DISMISSED.into();
                record.resolved_at_ms = dismissed.dismissed_at_ms;
                Ok(state)
            }
            Some(GatewayIngressEventCase::PoisonReplayed(replayed)) => {
                let record = state.record_mut(&replayed.delivery_id)?;
                check_recorded_at(record, replayed.recorded_at_ms)?;
                if poison_record_resolved(record) {
                    return Err(GatewayIngressError::AlreadyResolved);
                }
                if Some(replayed.attempt) != record.replay_attempts.checked_add(1) {
                    return Err(GatewayIngressError::ReplayAttemptConflict);
                }
                record.resolution = state_v1::GatewayPoisonResolution::GATEWAY_POISON_RESOLUTION_REPLAYED.into();
                record.resolved_at_ms = replayed.replayed_at_ms;
                Ok(state)
            }
            Some(GatewayIngressEventCase::PoisonReplayFailed(failed)) => {
                let record = state.record_mut(&failed.delivery_id)?;
                check_recorded_at(record, failed.recorded_at_ms)?;
                if poison_record_resolved(record) {
                    return Err(GatewayIngressError::AlreadyResolved);
                }
                if Some(failed.attempt) != record.replay_attempts.checked_add(1) {
                    return Err(GatewayIngressError::ReplayAttemptConflict);
                }
                record.replay_attempts = failed.attempt;
                record.reason = failed.reason.clone();
                Ok(state)
            }
            Some(GatewayIngressEventCase::PoisonExpired(expired)) => {
                let before = state.0.poison_records.len();
                state
                    .0
                    .poison_records
                    .retain(|record| record.delivery_id != expired.delivery_id);
                if state.0.poison_records.len() == before {
                    return Err(GatewayIngressError::NotRecorded);
                }
                Ok(state)
            }
            Some(GatewayIngressEventCase::PoisonLocated(located)) => {
                let record = state.record_mut(&located.delivery_id)?;
                if located.event_sequence == 0 || record.recorded_at_ms != located.recorded_at_ms {
                    return Err(GatewayIngressError::InvalidEvent);
                }
                record.recorded_event_sequence = located.event_sequence;
                Ok(state)
            }
            None => Err(GatewayIngressError::InvalidEvent),
        }
    }
}

impl Terminal for GatewayIngressState {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
}

/// An action event that names its record must name the current one. Events
/// written before actions named their record carry zero and are accepted.
fn check_recorded_at(record: &state_v1::GatewayPoisonRecord, recorded_at_ms: u64) -> Result<(), GatewayIngressError> {
    if recorded_at_ms != 0 && record.recorded_at_ms != recorded_at_ms {
        return Err(GatewayIngressError::InvalidEvent);
    }
    Ok(())
}

fn expired_events(state: &GatewayIngressState, now_ms: u64, first: Option<&str>) -> Vec<GatewayIngressEvent> {
    state
        .expired_delivery_ids(now_ms, first, MAX_GATEWAY_POISON_EXPIRIES_PER_DECISION)
        .into_iter()
        .map(|delivery_id| GatewayIngressEvent {
            event: Some(GatewayIngressEventCase::PoisonExpired(Box::new(
                v1::GatewayPoisonExpired { delivery_id },
            ))),
        })
        .collect()
}

/// Prepends up to [`MAX_GATEWAY_POISON_EXPIRIES_PER_DECISION`] expiries to
/// `last`, the event the command itself writes. `own` names a delivery whose
/// expired record must be pruned in this decision.
fn with_expired(
    state: &GatewayIngressState,
    now_ms: u64,
    own: Option<&str>,
    last: GatewayIngressEvent,
) -> Events<GatewayIngressEvent> {
    let mut events = expired_events(state, now_ms, own);
    events.push(last);
    let first = events.remove(0);
    Events::from_first(first, events)
}

/// The original delivery a poison record keeps for replay.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GatewayPoisonDelivery {
    pub delivery_id: String,
    pub subject: String,
    pub stream_sequence: u64,
    pub headers: Vec<(String, String)>,
    pub payload: Vec<u8>,
}

impl GatewayPoisonDelivery {
    pub fn payload_sha256(&self) -> String {
        gateway_payload_sha256(&self.payload)
    }
}

/// Hex SHA-256 of a gateway delivery body, as poison records store it.
pub fn gateway_payload_sha256(payload: &[u8]) -> String {
    hex::encode(Sha256::digest(payload))
}

/// Records one poison gateway delivery and prunes records whose retention has
/// elapsed.
#[derive(Clone, Debug)]
pub struct RecordGatewayPoison {
    pub stream_id: String,
    pub integration: GatewayIntegration,
    pub delivery: GatewayPoisonDelivery,
    pub reason: String,
    pub recorded_at_ms: u64,
    pub retention: Duration,
}

impl RecordGatewayPoison {
    pub fn new(
        integration: GatewayIntegration,
        delivery: GatewayPoisonDelivery,
        reason: impl Into<String>,
        recorded_at_ms: u64,
        retention: Duration,
    ) -> Self {
        let stream_id = gateway_poison_stream_id(&integration);
        Self {
            stream_id,
            integration,
            delivery,
            reason: reason.into(),
            recorded_at_ms,
            retention,
        }
    }

    fn expires_at_ms(&self) -> u64 {
        let retention = u64::try_from(self.retention.as_millis()).unwrap_or(u64::MAX);
        self.recorded_at_ms.saturating_add(retention)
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

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        if command.delivery.delivery_id.trim().is_empty() || command.retention.is_zero() {
            return Err(GatewayIngressError::InvalidEvent);
        }
        if command.stream_id != gateway_poison_stream_id(&command.integration) {
            return Err(GatewayIngressError::StreamMismatch);
        }
        if state
            .record(&command.delivery.delivery_id)
            .is_some_and(|record| !poison_record_expired(record, command.recorded_at_ms))
        {
            return Err(GatewayIngressError::AlreadyRecorded);
        }
        state.check_integration(&command.integration)?;
        let payload_retained = command.delivery.payload.len() <= MAX_RETAINED_POISON_PAYLOAD_BYTES;
        let recorded = GatewayIngressEvent {
            event: Some(GatewayIngressEventCase::PoisonRecorded(Box::new(
                v1::GatewayPoisonRecorded {
                    integration: v1::ProviderIntegration::from(&command.integration).into(),
                    delivery_id: command.delivery.delivery_id.clone(),
                    subject: command.delivery.subject.clone(),
                    reason: command.reason.clone(),
                    payload_sha256: command.delivery.payload_sha256(),
                    recorded_at_ms: command.recorded_at_ms,
                    expires_at_ms: command.expires_at_ms(),
                    stream_sequence: command.delivery.stream_sequence,
                    headers: command
                        .delivery
                        .headers
                        .iter()
                        .map(|(name, value)| v1::GatewayDeliveryHeader {
                            name: name.clone(),
                            value: value.clone(),
                        })
                        .collect(),
                    payload: if payload_retained {
                        command.delivery.payload.clone()
                    } else {
                        Vec::new()
                    },
                    payload_retained,
                },
            ))),
        };
        Ok(Decision::events(with_expired(
            state,
            command.recorded_at_ms,
            Some(&command.delivery.delivery_id),
            recorded,
        )))
    }
}

/// Resolves an open poison record without replaying it. `recorded_at_ms`
/// names the record, so a dismissal read against an earlier record of the
/// same delivery never resolves a later one.
#[derive(Clone, Debug)]
pub struct DismissGatewayPoison {
    pub stream_id: String,
    pub integration: GatewayIntegration,
    pub delivery_id: String,
    pub recorded_at_ms: u64,
    pub now_ms: u64,
}

impl DismissGatewayPoison {
    pub fn new(
        integration: GatewayIntegration,
        delivery_id: impl Into<String>,
        recorded_at_ms: u64,
        now_ms: u64,
    ) -> Self {
        Self {
            stream_id: gateway_poison_stream_id(&integration),
            integration,
            delivery_id: delivery_id.into(),
            recorded_at_ms,
            now_ms,
        }
    }
}

impl Decider for DismissGatewayPoison {
    type StreamId = str;
    type State = GatewayIngressState;
    type Event = GatewayIngressEvent;
    type DecideError = GatewayIngressError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        if command.stream_id != gateway_poison_stream_id(&command.integration) {
            return Err(GatewayIngressError::StreamMismatch);
        }
        state.check_integration(&command.integration)?;
        state.check_named_record(&command.delivery_id, command.recorded_at_ms)?;
        state.open_record(&command.delivery_id, command.now_ms)?;
        let dismissed = GatewayIngressEvent {
            event: Some(GatewayIngressEventCase::PoisonDismissed(Box::new(
                v1::GatewayPoisonDismissed {
                    delivery_id: command.delivery_id.clone(),
                    dismissed_at_ms: command.now_ms,
                    recorded_at_ms: command.recorded_at_ms,
                },
            ))),
        };
        Ok(Decision::events(with_expired(state, command.now_ms, None, dismissed)))
    }
}

/// How one replay attempt of a poison record settled.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GatewayPoisonReplayOutcome {
    Succeeded,
    Failed { reason: String },
}

/// Records the outcome of one replay attempt. A successful attempt resolves
/// the record; a failed attempt keeps it open with the new failure as its
/// reason. `attempt` must be the record's next attempt number, so two
/// concurrent replays cannot both settle the same attempt. `recorded_at_ms`
/// names the record, so an attempt read against an earlier record of the
/// same delivery never settles a later one.
#[derive(Clone, Debug)]
pub struct ReplayGatewayPoison {
    pub stream_id: String,
    pub integration: GatewayIntegration,
    pub delivery_id: String,
    pub recorded_at_ms: u64,
    pub attempt: u64,
    pub outcome: GatewayPoisonReplayOutcome,
    pub now_ms: u64,
}

impl ReplayGatewayPoison {
    pub fn new(
        integration: GatewayIntegration,
        delivery_id: impl Into<String>,
        recorded_at_ms: u64,
        attempt: u64,
        outcome: GatewayPoisonReplayOutcome,
        now_ms: u64,
    ) -> Self {
        Self {
            stream_id: gateway_poison_stream_id(&integration),
            integration,
            delivery_id: delivery_id.into(),
            recorded_at_ms,
            attempt,
            outcome,
            now_ms,
        }
    }
}

impl Decider for ReplayGatewayPoison {
    type StreamId = str;
    type State = GatewayIngressState;
    type Event = GatewayIngressEvent;
    type DecideError = GatewayIngressError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        if command.stream_id != gateway_poison_stream_id(&command.integration) {
            return Err(GatewayIngressError::StreamMismatch);
        }
        state.check_integration(&command.integration)?;
        state.check_named_record(&command.delivery_id, command.recorded_at_ms)?;
        let record = state.open_record(&command.delivery_id, command.now_ms)?;
        if !poison_record_replayable(record) {
            return Err(GatewayIngressError::NotReplayable);
        }
        if Some(command.attempt) != record.replay_attempts.checked_add(1) {
            return Err(GatewayIngressError::ReplayAttemptConflict);
        }
        let event = match &command.outcome {
            GatewayPoisonReplayOutcome::Succeeded => {
                GatewayIngressEventCase::PoisonReplayed(Box::new(v1::GatewayPoisonReplayed {
                    delivery_id: command.delivery_id.clone(),
                    attempt: command.attempt,
                    replayed_at_ms: command.now_ms,
                    recorded_at_ms: command.recorded_at_ms,
                }))
            }
            GatewayPoisonReplayOutcome::Failed { reason } => {
                GatewayIngressEventCase::PoisonReplayFailed(Box::new(v1::GatewayPoisonReplayFailed {
                    delivery_id: command.delivery_id.clone(),
                    attempt: command.attempt,
                    reason: reason.clone(),
                    recorded_at_ms: command.recorded_at_ms,
                }))
            }
        };
        let event = GatewayIngressEvent { event: Some(event) };
        Ok(Decision::events(with_expired(state, command.now_ms, None, event)))
    }
}

/// Prunes poison records whose retention has elapsed, at most
/// [`MAX_GATEWAY_POISON_EXPIRIES_PER_DECISION`] per decision. Run it again
/// until it reports [`GatewayIngressError::NothingExpired`] to clear a larger
/// backlog.
#[derive(Clone, Debug)]
pub struct ExpireGatewayPoison {
    pub stream_id: String,
    pub integration: GatewayIntegration,
    pub now_ms: u64,
}

impl ExpireGatewayPoison {
    pub fn new(integration: GatewayIntegration, now_ms: u64) -> Self {
        Self {
            stream_id: gateway_poison_stream_id(&integration),
            integration,
            now_ms,
        }
    }
}

impl Decider for ExpireGatewayPoison {
    type StreamId = str;
    type State = GatewayIngressState;
    type Event = GatewayIngressEvent;
    type DecideError = GatewayIngressError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        if command.stream_id != gateway_poison_stream_id(&command.integration) {
            return Err(GatewayIngressError::StreamMismatch);
        }
        state.check_integration(&command.integration)?;
        Events::from_vec(expired_events(state, command.now_ms, None))
            .map(Decision::events)
            .ok_or(GatewayIngressError::NothingExpired)
    }
}

/// Notes the store position of the event that recorded a delivery, so replay
/// reads that one event directly.
#[derive(Clone, Debug)]
pub struct LocateGatewayPoison {
    pub stream_id: String,
    pub integration: GatewayIntegration,
    pub delivery_id: String,
    pub recorded_at_ms: u64,
    pub event_sequence: u64,
}

impl LocateGatewayPoison {
    pub fn new(
        integration: GatewayIntegration,
        delivery_id: impl Into<String>,
        recorded_at_ms: u64,
        event_sequence: u64,
    ) -> Self {
        Self {
            stream_id: gateway_poison_stream_id(&integration),
            integration,
            delivery_id: delivery_id.into(),
            recorded_at_ms,
            event_sequence,
        }
    }
}

impl Decider for LocateGatewayPoison {
    type StreamId = str;
    type State = GatewayIngressState;
    type Event = GatewayIngressEvent;
    type DecideError = GatewayIngressError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if command.stream_id != gateway_poison_stream_id(&command.integration) {
            return Err(GatewayIngressError::StreamMismatch);
        }
        if command.event_sequence == 0 {
            return Err(GatewayIngressError::InvalidEvent);
        }
        state.check_integration(&command.integration)?;
        let record = state
            .record(&command.delivery_id)
            .filter(|record| record.recorded_at_ms == command.recorded_at_ms)
            .ok_or(GatewayIngressError::NotRecorded)?;
        if record.recorded_event_sequence != 0 {
            return Err(GatewayIngressError::AlreadyLocated);
        }
        Ok(Decision::event(GatewayIngressEvent {
            event: Some(GatewayIngressEventCase::PoisonLocated(Box::new(
                v1::GatewayPoisonLocated {
                    delivery_id: command.delivery_id.clone(),
                    recorded_at_ms: command.recorded_at_ms,
                    event_sequence: command.event_sequence,
                },
            ))),
        }))
    }
}

#[cfg(test)]
mod tests;
