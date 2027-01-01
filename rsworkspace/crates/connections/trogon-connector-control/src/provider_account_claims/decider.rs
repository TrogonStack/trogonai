use std::convert::Infallible;

use base64::Engine as _;
use buffa::{Message as _, MessageName as _};
use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, TerminalCheck, WritePrecondition};
use trogon_decider_runtime::{EventData, EventDecode, EventEncode, EventIdentity, EventPayloadError, EventType};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::account_claims::state::v1alpha1 as state_v1;
use trogonai_connections_proto::account_claims::v1alpha1 as v1;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderAccountClaimEvolveError {
    #[error("provider account claim stream already has a genesis event")]
    AlreadyStarted,
    #[error("provider account claim stream has no genesis event")]
    MissingGenesis,
    #[error("provider account claim event is missing its payload")]
    MissingEvent,
    #[error("provider account claim event belongs to another claim or project")]
    IdentityMismatch,
    #[error("the command names a connection other than the claim's holder")]
    HolderMismatch,
    #[error("provider account claim fingerprint does not match the claim identity")]
    FingerprintMismatch,
    #[error("provider account claim event is invalid: {0}")]
    Invalid(String),
    #[error("provider account claim lifecycle does not allow this event")]
    LifecycleConflict,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderAccountClaimCommandError {
    #[error("provider account claim already exists")]
    AlreadyExists,
    #[error("provider account claim does not exist")]
    NotFound,
    #[error("another connection holds or is bound to this provider account")]
    AlreadyHeld,
    #[error("the command names a connection other than the claim's holder")]
    HolderMismatch,
    #[error("the fingerprint differs from the one this claim was created for")]
    FingerprintMismatch,
    #[error("provider account claim command is invalid: {0}")]
    Invalid(String),
    #[error("provider account claim command belongs to another claim or project")]
    IdentityMismatch,
    #[error("provider account claim lifecycle does not allow this command")]
    LifecycleConflict,
}

/// Folded state of one ProviderAccountClaim stream.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderAccountClaimState(state_v1::State);

impl Default for ProviderAccountClaimState {
    fn default() -> Self {
        Self(state_v1::State {
            state: Some(state_v1::state::State::Missing(Box::default())),
        })
    }
}

impl ProviderAccountClaimState {
    pub fn present(&self) -> Option<&state_v1::ProviderAccountClaim> {
        match &self.0.state {
            Some(state_v1::state::State::Present(claim)) => Some(claim),
            _ => None,
        }
    }

    pub fn is_missing(&self) -> bool {
        matches!(self.0.state, Some(state_v1::state::State::Missing(_)))
    }

    pub fn lifecycle(&self) -> Option<v1::ProviderAccountClaimLifecycle> {
        self.present()?.lifecycle.as_known()
    }

    pub fn into_present(self) -> Option<state_v1::ProviderAccountClaim> {
        match self.0.state {
            Some(state_v1::state::State::Present(claim)) => Some(*claim),
            _ => None,
        }
    }

    fn from_present(claim: state_v1::ProviderAccountClaim) -> Self {
        Self(state_v1::State {
            state: Some(state_v1::state::State::Present(Box::new(claim))),
        })
    }
}

/// One event on a ProviderAccountClaim stream.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderAccountClaimEvent(pub v1::ProviderAccountClaimEvent);

impl ProviderAccountClaimEvent {
    pub fn into_inner(self) -> v1::ProviderAccountClaimEvent {
        self.0
    }
}

macro_rules! event_conversion {
    ($type:ty, $variant:ident) => {
        impl From<$type> for ProviderAccountClaimEvent {
            fn from(event: $type) -> Self {
                Self(v1::ProviderAccountClaimEvent {
                    event: Some(v1::provider_account_claim_event::Event::$variant(Box::new(event))),
                })
            }
        }
    };
}

event_conversion!(v1::ProviderAccountHeld, Held);
event_conversion!(v1::ProviderAccountBound, Bound);
event_conversion!(v1::ProviderAccountReleased, Released);
event_conversion!(v1::ProvisionedAccountHeld, ProvisionedHeld);

impl EventType for ProviderAccountClaimEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        match self.0.event.as_ref() {
            Some(v1::provider_account_claim_event::Event::Held(_)) => Ok(v1::ProviderAccountHeld::FULL_NAME),
            Some(v1::provider_account_claim_event::Event::Bound(_)) => Ok(v1::ProviderAccountBound::FULL_NAME),
            Some(v1::provider_account_claim_event::Event::Released(_)) => Ok(v1::ProviderAccountReleased::FULL_NAME),
            Some(v1::provider_account_claim_event::Event::ProvisionedHeld(_)) => {
                Ok(v1::ProvisionedAccountHeld::FULL_NAME)
            }
            None => Err(EventPayloadError::MissingEvent),
        }
    }
}

impl EventEncode for ProviderAccountClaimEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self.0.event.as_ref() {
            Some(v1::provider_account_claim_event::Event::Held(event)) => Ok(event.encode_to_vec()),
            Some(v1::provider_account_claim_event::Event::Bound(event)) => Ok(event.encode_to_vec()),
            Some(v1::provider_account_claim_event::Event::Released(event)) => Ok(event.encode_to_vec()),
            Some(v1::provider_account_claim_event::Event::ProvisionedHeld(event)) => Ok(event.encode_to_vec()),
            None => Err(EventPayloadError::MissingEvent),
        }
    }
}

impl EventDecode for ProviderAccountClaimEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        let decoded = if event.event_type == v1::ProviderAccountHeld::FULL_NAME {
            v1::ProviderAccountHeld::decode_from_slice(event.payload).map(v1::provider_account_claim_event::Event::from)
        } else if event.event_type == v1::ProviderAccountBound::FULL_NAME {
            v1::ProviderAccountBound::decode_from_slice(event.payload)
                .map(v1::provider_account_claim_event::Event::from)
        } else if event.event_type == v1::ProviderAccountReleased::FULL_NAME {
            v1::ProviderAccountReleased::decode_from_slice(event.payload)
                .map(v1::provider_account_claim_event::Event::from)
        } else if event.event_type == v1::ProvisionedAccountHeld::FULL_NAME {
            v1::ProvisionedAccountHeld::decode_from_slice(event.payload)
                .map(v1::provider_account_claim_event::Event::from)
        } else {
            return Ok(None);
        };
        match decoded {
            Ok(event) => Ok(Some(Self(v1::ProviderAccountClaimEvent { event: Some(event) }))),
            Err(error) => Err(EventPayloadError::Decode(error)),
        }
    }
}

impl EventIdentity for ProviderAccountClaimEvent {}

fn invalid(message: impl Into<String>) -> ProviderAccountClaimEvolveError {
    ProviderAccountClaimEvolveError::Invalid(message.into())
}

fn command_invalid(message: impl Into<String>) -> ProviderAccountClaimCommandError {
    ProviderAccountClaimCommandError::Invalid(message.into())
}

fn claim_id_text(claim_id: &types::ProviderAccountClaimId) -> Option<&str> {
    Some(claim_id.value.as_str()).filter(|value| !value.is_empty())
}

fn parent_project_id(parent: &types::ProjectResourceParent) -> Option<&str> {
    parent
        .project_id
        .as_option()
        .map(|id| id.value.as_str())
        .filter(|id| !id.is_empty())
}

fn validate_fingerprint(
    fingerprint: &types::ProviderAccountFingerprint,
) -> Result<(), ProviderAccountClaimEvolveError> {
    if fingerprint.generation == 0 || fingerprint.value.len() != 32 {
        return Err(invalid("fingerprint must be a 32-byte value at a positive generation"));
    }
    Ok(())
}

/// Derives the canonical claim id from the opaque custody fingerprint.
///
/// Custody computes the fingerprint over the reviewed canonical identity
/// tuple. The claim id is `g`, the fingerprint generation in unsigned decimal,
/// `_`, then the unpadded base64url fingerprint value. No provider identifier
/// is an input, so the stream name reveals no account id and concurrent
/// attempts for one account name one stream.
pub fn claim_id_for_fingerprint(
    fingerprint: &types::ProviderAccountFingerprint,
) -> Option<types::ProviderAccountClaimId> {
    if validate_fingerprint(fingerprint).is_err() {
        return None;
    }
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&fingerprint.value);
    Some(types::ProviderAccountClaimId {
        value: format!("g{}_{encoded}", fingerprint.generation),
    })
}

fn require_claim_identity(
    claim_id: &types::ProviderAccountClaimId,
    fingerprint: &types::ProviderAccountFingerprint,
) -> Result<(), ProviderAccountClaimEvolveError> {
    if claim_id_text(claim_id).is_none() {
        return Err(invalid("missing claim id"));
    }
    validate_fingerprint(fingerprint)?;
    if claim_id_for_fingerprint(fingerprint).as_ref() != Some(claim_id) {
        return Err(ProviderAccountClaimEvolveError::FingerprintMismatch);
    }
    Ok(())
}

fn validate_parent(parent: &types::ProjectResourceParent) -> Result<(), ProviderAccountClaimEvolveError> {
    if parent_project_id(parent).is_none() {
        return Err(invalid("missing project id"));
    }
    Ok(())
}

fn validate_provisioning(
    provisioning: &types::ProvisioningRef,
) -> Result<&types::ConnectionRef, ProviderAccountClaimEvolveError> {
    if provisioning
        .operation_id
        .as_option()
        .is_none_or(|id| id.value.is_empty())
    {
        return Err(invalid("missing provisioning operation id"));
    }
    if provisioning.authorization_generation != 1 {
        return Err(invalid("only first activation takes a provisioned account hold"));
    }
    if provisioning.owner.is_unset() {
        return Err(invalid("missing provisioning owner"));
    }
    let connection = provisioning
        .connection
        .as_option()
        .ok_or_else(|| invalid("missing provisioning connection"))?;
    if connection
        .connection_id
        .as_option()
        .is_none_or(|id| id.value.is_empty())
    {
        return Err(invalid("missing provisioning connection id"));
    }
    let parent = connection
        .resource_parent
        .as_option()
        .ok_or_else(|| invalid("missing provisioning resource parent"))?;
    validate_parent(parent)?;
    if let Some(types::connection_owner::Owner::Project(project)) =
        provisioning.owner.as_option().and_then(|owner| owner.owner.as_ref())
        && project.project_id.as_option() != parent.project_id.as_option()
    {
        return Err(invalid("project owner must equal the custody parent"));
    }
    Ok(connection)
}

impl Terminal for ProviderAccountClaimState {
    type Outcome = Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        // A released account can be held again.
        None
    }
}

impl Evolve<ProviderAccountClaimEvent> for ProviderAccountClaimState {
    type Error = ProviderAccountClaimEvolveError;

    fn evolve(self, event: &ProviderAccountClaimEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        let existing = match state.0.state.as_mut() {
            Some(state_v1::state::State::Present(claim)) => Some(claim.as_mut()),
            _ => None,
        };
        match event
            .0
            .event
            .as_ref()
            .ok_or(ProviderAccountClaimEvolveError::MissingEvent)?
        {
            v1::provider_account_claim_event::Event::Held(held) => {
                let claim_id = held.claim_id.as_option().ok_or_else(|| invalid("missing claim id"))?;
                let fingerprint = held
                    .fingerprint
                    .as_option()
                    .ok_or_else(|| invalid("missing fingerprint"))?;
                validate_fingerprint(fingerprint)?;
                let parent = held
                    .resource_parent
                    .as_option()
                    .ok_or_else(|| invalid("missing resource parent"))?;
                validate_parent(parent)?;
                if held.connection_id.as_option().is_none_or(|id| id.value.is_empty()) {
                    return Err(invalid("missing holder connection id"));
                }
                if held.attempt_id.as_option().is_none_or(|id| id.value.is_empty()) {
                    return Err(invalid("missing holding attempt id"));
                }
                match existing {
                    None => {
                        require_claim_identity(claim_id, fingerprint)?;
                        state = Self::from_present(state_v1::ProviderAccountClaim {
                            claim_id: held.claim_id.clone(),
                            fingerprint: held.fingerprint.clone(),
                            lifecycle: v1::ProviderAccountClaimLifecycle::Held.into(),
                            holder: held.connection_id.clone(),
                            holding_attempt_id: held.attempt_id.clone(),
                            resource_parent: held.resource_parent.clone(),
                            provisioning: Default::default(),
                        });
                    }
                    Some(claim) => {
                        if claim.lifecycle.as_known() != Some(v1::ProviderAccountClaimLifecycle::Released) {
                            return Err(ProviderAccountClaimEvolveError::AlreadyStarted);
                        }
                        if claim.claim_id.as_option() != Some(claim_id)
                            || claim.resource_parent.as_option() != Some(parent)
                        {
                            return Err(ProviderAccountClaimEvolveError::IdentityMismatch);
                        }
                        if claim.fingerprint.as_option() != Some(fingerprint) {
                            return Err(ProviderAccountClaimEvolveError::FingerprintMismatch);
                        }
                        claim.lifecycle = v1::ProviderAccountClaimLifecycle::Held.into();
                        claim.holder = held.connection_id.clone();
                        claim.holding_attempt_id = held.attempt_id.clone();
                        claim.provisioning = Default::default();
                    }
                }
            }
            v1::provider_account_claim_event::Event::ProvisionedHeld(held) => {
                if existing.is_some() {
                    return Err(ProviderAccountClaimEvolveError::AlreadyStarted);
                }
                let claim_id = held.claim_id.as_option().ok_or_else(|| invalid("missing claim id"))?;
                let fingerprint = held
                    .fingerprint
                    .as_option()
                    .ok_or_else(|| invalid("missing fingerprint"))?;
                require_claim_identity(claim_id, fingerprint)?;
                let provisioning = held
                    .provisioning
                    .as_option()
                    .ok_or_else(|| invalid("missing provisioning reference"))?;
                let connection = validate_provisioning(provisioning)?;
                state = Self::from_present(state_v1::ProviderAccountClaim {
                    claim_id: held.claim_id.clone(),
                    fingerprint: held.fingerprint.clone(),
                    lifecycle: v1::ProviderAccountClaimLifecycle::Held.into(),
                    holder: connection.connection_id.clone(),
                    holding_attempt_id: Default::default(),
                    resource_parent: connection.resource_parent.clone(),
                    provisioning: held.provisioning.clone(),
                });
            }
            v1::provider_account_claim_event::Event::Bound(bound) => {
                let claim = existing.ok_or(ProviderAccountClaimEvolveError::MissingGenesis)?;
                if claim.lifecycle.as_known() != Some(v1::ProviderAccountClaimLifecycle::Held) {
                    return Err(ProviderAccountClaimEvolveError::LifecycleConflict);
                }
                let claim_id = bound.claim_id.as_option().ok_or_else(|| invalid("missing claim id"))?;
                let parent = bound
                    .resource_parent
                    .as_option()
                    .ok_or_else(|| invalid("missing resource parent"))?;
                if claim.claim_id.as_option() != Some(claim_id) || claim.resource_parent.as_option() != Some(parent) {
                    return Err(ProviderAccountClaimEvolveError::IdentityMismatch);
                }
                if claim.holder.as_option() != bound.connection_id.as_option() {
                    return Err(ProviderAccountClaimEvolveError::HolderMismatch);
                }
                claim.lifecycle = v1::ProviderAccountClaimLifecycle::Bound.into();
                claim.holding_attempt_id = Default::default();
                claim.provisioning = Default::default();
            }
            v1::provider_account_claim_event::Event::Released(released) => {
                let claim = existing.ok_or(ProviderAccountClaimEvolveError::MissingGenesis)?;
                if !matches!(
                    claim.lifecycle.as_known(),
                    Some(v1::ProviderAccountClaimLifecycle::Held | v1::ProviderAccountClaimLifecycle::Bound)
                ) {
                    return Err(ProviderAccountClaimEvolveError::LifecycleConflict);
                }
                let claim_id = released
                    .claim_id
                    .as_option()
                    .ok_or_else(|| invalid("missing claim id"))?;
                let parent = released
                    .resource_parent
                    .as_option()
                    .ok_or_else(|| invalid("missing resource parent"))?;
                if claim.claim_id.as_option() != Some(claim_id) || claim.resource_parent.as_option() != Some(parent) {
                    return Err(ProviderAccountClaimEvolveError::IdentityMismatch);
                }
                if claim.holder.as_option() != released.connection_id.as_option() {
                    return Err(ProviderAccountClaimEvolveError::HolderMismatch);
                }
                if released
                    .reason
                    .as_known()
                    .is_none_or(|reason| reason == v1::ProviderAccountReleaseReason::Unspecified)
                {
                    return Err(invalid("release reason is required"));
                }
                claim.lifecycle = v1::ProviderAccountClaimLifecycle::Released.into();
                claim.holder = Default::default();
                claim.holding_attempt_id = Default::default();
                claim.provisioning = Default::default();
            }
        }
        Ok(state)
    }
}

/// Genesis hold for an account that has never been claimed under this boundary.
#[derive(Clone, Debug, PartialEq)]
pub struct HoldProviderAccount(v1::HoldProviderAccount);

/// Genesis hold for a provisioned account's first activation.
#[derive(Clone, Debug, PartialEq)]
pub struct HoldProvisionedAccount(v1::HoldProvisionedAccount);

/// Re-hold of a Released claim at its observed revision.
#[derive(Clone, Debug, PartialEq)]
pub struct ReholdProviderAccount(v1::HoldProviderAccount);

/// Bind command, exposed as its own type for symmetry with the proto command.
#[derive(Clone, Debug, PartialEq)]
pub struct BindProviderAccount(v1::BindProviderAccount);

/// Release command, exposed as its own type for symmetry with the proto command.
#[derive(Clone, Debug, PartialEq)]
pub struct ReleaseProviderAccount(v1::ReleaseProviderAccount);

/// Any command that advances an existing ProviderAccountClaim stream.
#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum ClaimTransition {
    Bind(BindProviderAccount),
    Release(ReleaseProviderAccount),
}

impl ClaimTransition {
    pub fn claim_id(&self) -> &str {
        match self {
            Self::Bind(command) => command.stream_id(),
            Self::Release(command) => command.stream_id(),
        }
    }

    pub fn parent(&self) -> &types::ProjectResourceParent {
        match self {
            Self::Bind(command) => command.parent(),
            Self::Release(command) => command.parent(),
        }
    }
}

fn require_command_identity(
    claim: &state_v1::ProviderAccountClaim,
    claim_id: &types::ProviderAccountClaimId,
    parent: &types::ProjectResourceParent,
) -> Result<(), ProviderAccountClaimCommandError> {
    if claim.claim_id.as_option() != Some(claim_id) || claim.resource_parent.as_option() != Some(parent) {
        return Err(ProviderAccountClaimCommandError::IdentityMismatch);
    }
    Ok(())
}

fn require_holder(
    claim: &state_v1::ProviderAccountClaim,
    connection_id: &types::ConnectionId,
) -> Result<(), ProviderAccountClaimCommandError> {
    if claim.holder.as_option() != Some(connection_id) {
        return Err(ProviderAccountClaimCommandError::HolderMismatch);
    }
    Ok(())
}

fn require_target(
    claim_id: Option<&types::ProviderAccountClaimId>,
    parent: Option<&types::ProjectResourceParent>,
    connection: Option<&types::ConnectionId>,
) -> Result<(), ProviderAccountClaimCommandError> {
    if claim_id.and_then(claim_id_text).is_none() {
        return Err(command_invalid("claim id is required"));
    }
    let parent = parent.ok_or_else(|| command_invalid("resource parent is required"))?;
    validate_parent(parent).map_err(|error| command_invalid(error.to_string()))?;
    if connection.is_none_or(|id| id.value.is_empty()) {
        return Err(command_invalid("holder connection id is required"));
    }
    Ok(())
}

fn require_new_identity(
    claim_id: Option<&types::ProviderAccountClaimId>,
    fingerprint: Option<&types::ProviderAccountFingerprint>,
) -> Result<(), ProviderAccountClaimCommandError> {
    let claim_id = claim_id.ok_or_else(|| command_invalid("claim id is required"))?;
    let fingerprint = fingerprint.ok_or_else(|| command_invalid("fingerprint is required"))?;
    require_claim_identity(claim_id, fingerprint).map_err(|error| match error {
        ProviderAccountClaimEvolveError::FingerprintMismatch => ProviderAccountClaimCommandError::FingerprintMismatch,
        other => command_invalid(other.to_string()),
    })
}

impl HoldProviderAccount {
    pub(super) fn parent(&self) -> &types::ProjectResourceParent {
        &self.0.resource_parent
    }
}

impl TryFrom<v1::HoldProviderAccount> for HoldProviderAccount {
    type Error = ProviderAccountClaimCommandError;

    fn try_from(command: v1::HoldProviderAccount) -> Result<Self, Self::Error> {
        require_new_identity(command.claim_id.as_option(), command.fingerprint.as_option())?;
        let parent = command
            .resource_parent
            .as_option()
            .ok_or_else(|| command_invalid("resource parent is required"))?;
        validate_parent(parent).map_err(|error| command_invalid(error.to_string()))?;
        if command.connection_id.as_option().is_none_or(|id| id.value.is_empty()) {
            return Err(command_invalid("holder connection id is required"));
        }
        if command.attempt_id.as_option().is_none_or(|id| id.value.is_empty()) {
            return Err(command_invalid("holding attempt id is required"));
        }
        Ok(Self(command))
    }
}

impl Decider for HoldProviderAccount {
    type StreamId = str;
    type State = ProviderAccountClaimState;
    type Event = ProviderAccountClaimEvent;
    type DecideError = ProviderAccountClaimCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.0.claim_id.value
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if let Some(claim) = state.present() {
            return Err(match claim.lifecycle.as_known() {
                Some(v1::ProviderAccountClaimLifecycle::Released) => {
                    ProviderAccountClaimCommandError::LifecycleConflict
                }
                _ => ProviderAccountClaimCommandError::AlreadyHeld,
            });
        }
        Ok(Decision::event(v1::ProviderAccountHeld {
            claim_id: command.0.claim_id.clone(),
            fingerprint: command.0.fingerprint.clone(),
            connection_id: command.0.connection_id.clone(),
            attempt_id: command.0.attempt_id.clone(),
            resource_parent: command.0.resource_parent.clone(),
        }))
    }
}

impl HoldProvisionedAccount {
    pub(super) fn parent(&self) -> &types::ProjectResourceParent {
        &self.0.provisioning.connection.resource_parent
    }
}

impl TryFrom<v1::HoldProvisionedAccount> for HoldProvisionedAccount {
    type Error = ProviderAccountClaimCommandError;

    fn try_from(command: v1::HoldProvisionedAccount) -> Result<Self, Self::Error> {
        require_new_identity(command.claim_id.as_option(), command.fingerprint.as_option())?;
        let provisioning = command
            .provisioning
            .as_option()
            .ok_or_else(|| command_invalid("provisioning reference is required"))?;
        validate_provisioning(provisioning).map_err(|error| command_invalid(error.to_string()))?;
        Ok(Self(command))
    }
}

impl Decider for HoldProvisionedAccount {
    type StreamId = str;
    type State = ProviderAccountClaimState;
    type Event = ProviderAccountClaimEvent;
    type DecideError = ProviderAccountClaimCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.0.claim_id.value
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if let Some(claim) = state.present() {
            return Err(match claim.lifecycle.as_known() {
                Some(v1::ProviderAccountClaimLifecycle::Released) => {
                    ProviderAccountClaimCommandError::LifecycleConflict
                }
                _ => ProviderAccountClaimCommandError::AlreadyHeld,
            });
        }
        Ok(Decision::event(v1::ProvisionedAccountHeld {
            claim_id: command.0.claim_id.clone(),
            fingerprint: command.0.fingerprint.clone(),
            provisioning: command.0.provisioning.clone(),
        }))
    }
}

impl ReholdProviderAccount {
    pub(super) fn parent(&self) -> &types::ProjectResourceParent {
        &self.0.resource_parent
    }
}

impl TryFrom<v1::HoldProviderAccount> for ReholdProviderAccount {
    type Error = ProviderAccountClaimCommandError;

    fn try_from(command: v1::HoldProviderAccount) -> Result<Self, Self::Error> {
        require_target(
            command.claim_id.as_option(),
            command.resource_parent.as_option(),
            command.connection_id.as_option(),
        )?;
        let fingerprint = command
            .fingerprint
            .as_option()
            .ok_or_else(|| command_invalid("fingerprint is required"))?;
        validate_fingerprint(fingerprint).map_err(|error| command_invalid(error.to_string()))?;
        if command.attempt_id.as_option().is_none_or(|id| id.value.is_empty()) {
            return Err(command_invalid("holding attempt id is required"));
        }
        Ok(Self(command))
    }
}

impl Decider for ReholdProviderAccount {
    type StreamId = str;
    type State = ProviderAccountClaimState;
    type Event = ProviderAccountClaimEvent;
    type DecideError = ProviderAccountClaimCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.0.claim_id.value
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let claim = state.present().ok_or(ProviderAccountClaimCommandError::NotFound)?;
        match claim.lifecycle.as_known() {
            Some(v1::ProviderAccountClaimLifecycle::Released) => {}
            Some(v1::ProviderAccountClaimLifecycle::Held | v1::ProviderAccountClaimLifecycle::Bound) => {
                return Err(ProviderAccountClaimCommandError::AlreadyHeld);
            }
            _ => return Err(ProviderAccountClaimCommandError::LifecycleConflict),
        }
        require_command_identity(claim, &command.0.claim_id, &command.0.resource_parent)?;
        if claim.fingerprint != command.0.fingerprint {
            return Err(ProviderAccountClaimCommandError::FingerprintMismatch);
        }
        Ok(Decision::event(v1::ProviderAccountHeld {
            claim_id: command.0.claim_id.clone(),
            fingerprint: command.0.fingerprint.clone(),
            connection_id: command.0.connection_id.clone(),
            attempt_id: command.0.attempt_id.clone(),
            resource_parent: command.0.resource_parent.clone(),
        }))
    }
}

impl BindProviderAccount {
    pub(super) fn parent(&self) -> &types::ProjectResourceParent {
        &self.0.resource_parent
    }
}

impl TryFrom<v1::BindProviderAccount> for BindProviderAccount {
    type Error = ProviderAccountClaimCommandError;

    fn try_from(command: v1::BindProviderAccount) -> Result<Self, Self::Error> {
        require_target(
            command.claim_id.as_option(),
            command.resource_parent.as_option(),
            command.connection_id.as_option(),
        )?;
        Ok(Self(command))
    }
}

impl TryFrom<v1::BindProviderAccount> for ClaimTransition {
    type Error = ProviderAccountClaimCommandError;

    fn try_from(command: v1::BindProviderAccount) -> Result<Self, Self::Error> {
        BindProviderAccount::try_from(command).map(Self::Bind)
    }
}

impl Decider for BindProviderAccount {
    type StreamId = str;
    type State = ProviderAccountClaimState;
    type Event = ProviderAccountClaimEvent;
    type DecideError = ProviderAccountClaimCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.0.claim_id.value
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        Ok(Decision::event(decide_bind(state, &command.0)?))
    }
}

impl ReleaseProviderAccount {
    pub(super) fn parent(&self) -> &types::ProjectResourceParent {
        &self.0.resource_parent
    }
}

impl TryFrom<v1::ReleaseProviderAccount> for ReleaseProviderAccount {
    type Error = ProviderAccountClaimCommandError;

    fn try_from(command: v1::ReleaseProviderAccount) -> Result<Self, Self::Error> {
        require_target(
            command.claim_id.as_option(),
            command.resource_parent.as_option(),
            command.connection_id.as_option(),
        )?;
        if command
            .reason
            .as_known()
            .is_none_or(|reason| reason == v1::ProviderAccountReleaseReason::Unspecified)
        {
            return Err(command_invalid("release reason is required"));
        }
        Ok(Self(command))
    }
}

impl TryFrom<v1::ReleaseProviderAccount> for ClaimTransition {
    type Error = ProviderAccountClaimCommandError;

    fn try_from(command: v1::ReleaseProviderAccount) -> Result<Self, Self::Error> {
        ReleaseProviderAccount::try_from(command).map(Self::Release)
    }
}

impl Decider for ReleaseProviderAccount {
    type StreamId = str;
    type State = ProviderAccountClaimState;
    type Event = ProviderAccountClaimEvent;
    type DecideError = ProviderAccountClaimCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.0.claim_id.value
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        Ok(Decision::event(decide_release(state, &command.0)?))
    }
}

impl Decider for ClaimTransition {
    type StreamId = str;
    type State = ProviderAccountClaimState;
    type Event = ProviderAccountClaimEvent;
    type DecideError = ProviderAccountClaimCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        self.claim_id()
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        match command {
            Self::Bind(command) => Ok(Decision::event(decide_bind(state, &command.0)?)),
            Self::Release(command) => Ok(Decision::event(decide_release(state, &command.0)?)),
        }
    }
}

fn decide_bind(
    state: &ProviderAccountClaimState,
    command: &v1::BindProviderAccount,
) -> Result<ProviderAccountClaimEvent, ProviderAccountClaimCommandError> {
    let claim = state.present().ok_or(ProviderAccountClaimCommandError::NotFound)?;
    if claim.lifecycle.as_known() != Some(v1::ProviderAccountClaimLifecycle::Held) {
        return Err(ProviderAccountClaimCommandError::LifecycleConflict);
    }
    require_command_identity(claim, &command.claim_id, &command.resource_parent)?;
    require_holder(claim, &command.connection_id)?;
    Ok(v1::ProviderAccountBound {
        claim_id: command.claim_id.clone(),
        connection_id: command.connection_id.clone(),
        resource_parent: command.resource_parent.clone(),
    }
    .into())
}

fn decide_release(
    state: &ProviderAccountClaimState,
    command: &v1::ReleaseProviderAccount,
) -> Result<ProviderAccountClaimEvent, ProviderAccountClaimCommandError> {
    let claim = state.present().ok_or(ProviderAccountClaimCommandError::NotFound)?;
    if !matches!(
        claim.lifecycle.as_known(),
        Some(v1::ProviderAccountClaimLifecycle::Held | v1::ProviderAccountClaimLifecycle::Bound)
    ) {
        return Err(ProviderAccountClaimCommandError::LifecycleConflict);
    }
    require_command_identity(claim, &command.claim_id, &command.resource_parent)?;
    require_holder(claim, &command.connection_id)?;
    Ok(v1::ProviderAccountReleased {
        claim_id: command.claim_id.clone(),
        connection_id: command.connection_id.clone(),
        reason: command.reason,
        resource_parent: command.resource_parent.clone(),
    }
    .into())
}
