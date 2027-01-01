use trogon_decider::{Active, Decider, Decision, Events, WritePrecondition};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    CleanupObligationKind, ConnectionHealthReason, CredentialOperationId, CredentialResourceParent,
    ProjectResourceParent, credential_resource_parent,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_credentials_proto::state::v1alpha1::Credential;
use trogonai_secrets_credentials_proto::v1alpha1::{
    CommitRefresh, CredentialCleanupDebtRecorded, CredentialInvalidated, CredentialKind, CredentialLifecycle,
    CredentialPurpose, CredentialRefreshCommitted, CredentialRefreshDispatched, CredentialRefreshOutcomeUnknown,
    CredentialRefreshRejected, CredentialRevoked, CredentialTokenSetPromoted, DispatchRefresh, InvalidateCredential,
    PromoteTokenBundle, RecordCredentialCleanupDebt, RecordRefreshOutcomeUnknown, RedispatchEvidence,
    RefreshRejectionReason, RefreshTrigger, RejectRefresh, RevokeCredential, TokenBundle,
};

use super::codec::CredentialHistoryEvent;
use super::error::CredentialHistoryCommandError;
use super::state::{
    CredentialHistoryState, authority_is_narrower, has_successor_version, is_valid_secret_ref, valid_sender_expiry,
};
use super::store::credential_history_stream_id;

fn missing_field() -> CredentialHistoryCommandError {
    CredentialHistoryCommandError::MissingField
}

fn invalid(message: impl Into<String>) -> CredentialHistoryCommandError {
    CredentialHistoryCommandError::Invalid(message.into())
}

fn observed_at_or_after(
    observed: &buffa_types::google::protobuf::Timestamp,
    deadline: &buffa_types::google::protobuf::Timestamp,
) -> bool {
    (observed.seconds, observed.nanos) >= (deadline.seconds, deadline.nanos)
}

fn require_secret_ref(secret_ref: Option<&SecretRef>) -> Result<&SecretRef, CredentialHistoryCommandError> {
    let secret_ref = secret_ref.ok_or_else(missing_field)?;
    if !is_valid_secret_ref(secret_ref) {
        return Err(invalid("secret_ref is not a 43 character base64url identifier"));
    }
    Ok(secret_ref)
}

fn command_stream(
    expected_parent: &CredentialResourceParent,
    parent: Option<&CredentialResourceParent>,
    secret: Option<&SecretRef>,
) -> Result<String, CredentialHistoryCommandError> {
    let parent = parent.ok_or_else(missing_field)?;
    if parent != expected_parent {
        return Err(CredentialHistoryCommandError::ScopeMismatch);
    }
    credential_history_stream_id(parent, secret.ok_or_else(missing_field)?).map_err(|error| invalid(error.to_string()))
}

fn require_project_parent(
    parent: &CredentialResourceParent,
) -> Result<&ProjectResourceParent, CredentialHistoryCommandError> {
    match parent.scope.as_ref() {
        Some(credential_resource_parent::Scope::Project(project)) => Ok(project),
        _ => Err(invalid("a live token set requires a project resource parent")),
    }
}

fn require_operation_id(
    operation_id: Option<&CredentialOperationId>,
) -> Result<&CredentialOperationId, CredentialHistoryCommandError> {
    let operation_id = operation_id.ok_or_else(missing_field)?;
    if operation_id.value.is_empty() {
        return Err(invalid("operation_id is empty"));
    }
    Ok(operation_id)
}

fn require_scope(
    credential: &Credential,
    secret_ref: &SecretRef,
    parent: &CredentialResourceParent,
) -> Result<(), CredentialHistoryCommandError> {
    if credential.secret_ref.as_option() != Some(secret_ref) || credential.resource_parent.as_option() != Some(parent) {
        return Err(CredentialHistoryCommandError::ScopeMismatch);
    }
    Ok(())
}

fn require_active_live(credential: &Credential) -> Result<(), CredentialHistoryCommandError> {
    if credential.kind.as_known() != Some(CredentialKind::OauthTokenSet)
        || credential.purpose.as_known() != Some(CredentialPurpose::Live)
    {
        return Err(CredentialHistoryCommandError::NotActive);
    }
    match credential.lifecycle.as_known() {
        Some(CredentialLifecycle::Active) => Ok(()),
        Some(CredentialLifecycle::Revoked | CredentialLifecycle::Destroyed | CredentialLifecycle::Retired) => {
            Err(CredentialHistoryCommandError::Terminal)
        }
        _ => Err(CredentialHistoryCommandError::NotActive),
    }
}

fn require_reconnectable(credential: &Credential) -> Result<(), CredentialHistoryCommandError> {
    if credential.kind.as_known() != Some(CredentialKind::OauthTokenSet)
        || credential.purpose.as_known() != Some(CredentialPurpose::Live)
    {
        return Err(CredentialHistoryCommandError::NotActive);
    }
    match credential.lifecycle.as_known() {
        Some(CredentialLifecycle::Active | CredentialLifecycle::Unusable) => Ok(()),
        Some(CredentialLifecycle::Revoked | CredentialLifecycle::Destroyed | CredentialLifecycle::Retired) => {
            Err(CredentialHistoryCommandError::Terminal)
        }
        _ => Err(CredentialHistoryCommandError::NotActive),
    }
}

fn require_token_bundle<'a>(
    bundle: Option<&'a TokenBundle>,
    secret_ref: &SecretRef,
) -> Result<&'a TokenBundle, CredentialHistoryCommandError> {
    let bundle = bundle.ok_or_else(missing_field)?;
    let version = bundle.secret_version_ref.as_option().ok_or_else(missing_field)?;
    if version.secret.as_option() != Some(secret_ref) || version.version == 0 {
        return Err(CredentialHistoryCommandError::ScopeMismatch);
    }
    let authority = bundle.granted_authority.as_option().ok_or_else(missing_field)?;
    if authority.evidence.as_known().is_none()
        || authority.evidence.as_known()
            == Some(trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ScopeEvidence::Unspecified)
    {
        return Err(invalid("bundle granted_authority evidence is unspecified"));
    }
    if bundle
        .access_expiry
        .as_option()
        .is_none_or(|expiry| expiry.evidence.is_none())
    {
        return Err(invalid("bundle access_expiry evidence is missing"));
    }
    Ok(bundle)
}

fn promoted_event(
    parent: &CredentialResourceParent,
    command: PromoteTokenBundle,
) -> Result<(String, CredentialTokenSetPromoted), CredentialHistoryCommandError> {
    let stream_id = command_stream(
        parent,
        command.resource_parent.as_option(),
        command.secret_ref.as_option(),
    )?;
    let secret_ref = &*command.secret_ref;
    let staged_secret_ref = require_secret_ref(command.staged_secret_ref.as_option())?;
    if staged_secret_ref == secret_ref {
        return Err(invalid("staged and live SecretRefs must differ"));
    }
    let project = require_project_parent(parent)?;
    let connection_id = command.connection_id.as_option().ok_or_else(missing_field)?;
    if connection_id.value.is_empty() {
        return Err(invalid("connection_id is empty"));
    }
    let attempt_ref = command.attempt_ref.as_option().ok_or_else(missing_field)?;
    if attempt_ref.resource_parent.as_option() != Some(project) {
        return Err(CredentialHistoryCommandError::ScopeMismatch);
    }
    if command.bundle_generation == 0 {
        return Err(invalid("bundle_generation is zero"));
    }
    require_token_bundle(command.bundle.as_option(), secret_ref)?;
    let protection = command.promotion_protection.as_option().ok_or_else(missing_field)?;
    if protection.stage_stream_revision == 0 {
        return Err(invalid("stage_stream_revision is zero"));
    }
    let binding = protection.binding.as_option().ok_or_else(missing_field)?;
    if binding.attempt_ref.as_option() != Some(attempt_ref)
        || binding
            .staged_bundle_ref
            .as_option()
            .and_then(|staged| staged.secret.as_option())
            != Some(staged_secret_ref)
        || binding.connection_id.as_option() != Some(connection_id)
    {
        return Err(CredentialHistoryCommandError::ScopeMismatch);
    }
    Ok((
        stream_id,
        CredentialTokenSetPromoted {
            secret_ref: command.secret_ref,
            connection_id: command.connection_id,
            attempt_ref: command.attempt_ref,
            staged_secret_ref: command.staged_secret_ref,
            bundle_generation: command.bundle_generation,
            bundle: command.bundle,
            resource_parent: command.resource_parent,
            promotion_protection: command.promotion_protection,
        },
    ))
}

/// Establishes a freshly promoted live token set at generation 1.
#[derive(Clone, Debug)]
pub struct PromoteTokenSet {
    stream_id: String,
    event: CredentialTokenSetPromoted,
}

impl PromoteTokenSet {
    pub fn new(
        parent: &CredentialResourceParent,
        command: PromoteTokenBundle,
    ) -> Result<Self, CredentialHistoryCommandError> {
        if command.bundle_generation != 1 {
            return Err(invalid("a fresh live token set starts at generation 1"));
        }
        let (stream_id, event) = promoted_event(parent, command)?;
        Ok(Self { stream_id, event })
    }
}

impl Decider for PromoteTokenSet {
    type StreamId = str;
    type State = CredentialHistoryState;
    type Event = CredentialHistoryEvent;
    type DecideError = CredentialHistoryCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.present().is_some() {
            return Err(CredentialHistoryCommandError::AlreadyExists);
        }
        Ok(Decision::event(command.event.clone()))
    }
}

/// Promotes a reconnect bundle over an existing live token set.
#[derive(Clone, Debug)]
pub struct ReconnectTokenSet {
    stream_id: String,
    event: CredentialTokenSetPromoted,
}

impl ReconnectTokenSet {
    pub fn new(
        parent: &CredentialResourceParent,
        command: PromoteTokenBundle,
    ) -> Result<Self, CredentialHistoryCommandError> {
        let (stream_id, event) = promoted_event(parent, command)?;
        Ok(Self { stream_id, event })
    }
}

impl Decider for ReconnectTokenSet {
    type StreamId = str;
    type State = CredentialHistoryState;
    type Event = CredentialHistoryEvent;
    type DecideError = CredentialHistoryCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let current = state.present().ok_or(CredentialHistoryCommandError::Missing)?;
        require_scope(current, &command.event.secret_ref, &command.event.resource_parent)?;
        require_reconnectable(current)?;
        if current.unsettled_refresh.is_set() {
            return Err(CredentialHistoryCommandError::RefreshPending);
        }
        let next_generation = current
            .bundle_generation
            .unwrap_or_default()
            .checked_add(1)
            .ok_or_else(|| invalid("bundle generation is exhausted"))?;
        if command.event.bundle_generation != next_generation {
            return Err(CredentialHistoryCommandError::GenerationMismatch);
        }
        Ok(Decision::event(command.event.clone()))
    }
}

/// Records the write-ahead refresh dispatch.
#[derive(Clone, Debug)]
pub struct DispatchRefreshCommand {
    stream_id: String,
    command: DispatchRefresh,
}

impl DispatchRefreshCommand {
    pub fn new(
        parent: &CredentialResourceParent,
        command: DispatchRefresh,
    ) -> Result<Self, CredentialHistoryCommandError> {
        let stream_id = command_stream(
            parent,
            command.resource_parent.as_option(),
            command.secret_ref.as_option(),
        )?;
        require_operation_id(command.operation_id.as_option())?;
        if command.expected_bundle_generation == 0 || command.fence == 0 {
            return Err(invalid("refresh generation and fence must be positive"));
        }
        let trigger = command
            .trigger
            .as_known()
            .filter(|trigger| *trigger != RefreshTrigger::Unspecified)
            .ok_or_else(|| invalid("refresh trigger is unspecified"))?;
        let redispatch = command.redispatch.as_option();
        if (trigger == RefreshTrigger::Recovery) != redispatch.is_some() {
            return Err(invalid("redispatch is present exactly for a recovery trigger"));
        }
        let sender_expires_at = command.sender_expires_at.as_option().ok_or_else(missing_field)?;
        if !valid_sender_expiry(sender_expires_at) {
            return Err(invalid("sender expiry is invalid"));
        }
        if let Some(redispatch) = redispatch {
            if redispatch
                .evidence
                .as_known()
                .is_none_or(|evidence| evidence == RedispatchEvidence::Unspecified)
            {
                return Err(invalid("redispatch evidence is unspecified"));
            }
            require_operation_id(redispatch.superseded_operation_id.as_option())?;
            if redispatch.superseded_operation_id == command.operation_id {
                return Err(CredentialHistoryCommandError::AlreadyApplied);
            }
        }
        Ok(Self { stream_id, command })
    }
}

impl Decider for DispatchRefreshCommand {
    type StreamId = str;
    type State = CredentialHistoryState;
    type Event = CredentialHistoryEvent;
    type DecideError = CredentialHistoryCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let command = &command.command;
        let current = state.present().ok_or(CredentialHistoryCommandError::Missing)?;
        require_scope(current, &command.secret_ref, &command.resource_parent)?;
        require_active_live(current)?;
        if command.expected_bundle_generation != current.bundle_generation.unwrap_or_default() {
            return Err(CredentialHistoryCommandError::GenerationMismatch);
        }
        if command.fence <= current.last_fence.unwrap_or_default() {
            return Err(CredentialHistoryCommandError::StaleFence);
        }
        match (current.unsettled_refresh.as_option(), command.redispatch.as_option()) {
            (Some(unsettled), Some(redispatch)) if unsettled.outcome_unknown => {
                if redispatch.superseded_operation_id != unsettled.operation_id {
                    return Err(CredentialHistoryCommandError::OperationMismatch);
                }
            }
            (Some(_), _) => return Err(CredentialHistoryCommandError::RefreshPending),
            (None, Some(_)) => return Err(CredentialHistoryCommandError::OperationMismatch),
            (None, None) => {}
        }
        Ok(Decision::event(CredentialRefreshDispatched {
            secret_ref: command.secret_ref.clone(),
            operation_id: command.operation_id.clone(),
            expected_bundle_generation: command.expected_bundle_generation,
            fence: command.fence,
            trigger: command.trigger,
            redispatch: command.redispatch.clone(),
            resource_parent: command.resource_parent.clone(),
            sender_expires_at: command.sender_expires_at.clone(),
        }))
    }
}

/// Settles a refresh with a committed replacement bundle.
#[derive(Clone, Debug)]
pub struct CommitRefreshCommand {
    stream_id: String,
    command: CommitRefresh,
}

impl CommitRefreshCommand {
    pub fn new(
        parent: &CredentialResourceParent,
        command: CommitRefresh,
    ) -> Result<Self, CredentialHistoryCommandError> {
        let stream_id = command_stream(
            parent,
            command.resource_parent.as_option(),
            command.secret_ref.as_option(),
        )?;
        require_operation_id(command.operation_id.as_option())?;
        if command.bundle_generation <= 1 {
            return Err(invalid("committed bundle generation must be greater than one"));
        }
        require_token_bundle(command.bundle.as_option(), &command.secret_ref)?;
        Ok(Self { stream_id, command })
    }

    pub(super) fn intent(&self) -> &CommitRefresh {
        &self.command
    }
}

impl Decider for CommitRefreshCommand {
    type StreamId = str;
    type State = CredentialHistoryState;
    type Event = CredentialHistoryEvent;
    type DecideError = CredentialHistoryCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let command = &command.command;
        let bundle = &*command.bundle;
        let current = state.present().ok_or(CredentialHistoryCommandError::Missing)?;
        require_scope(current, &command.secret_ref, &command.resource_parent)?;
        require_active_live(current)?;
        match current.unsettled_refresh.as_option() {
            Some(unsettled) => {
                if unsettled.operation_id != command.operation_id
                    || unsettled.expected_bundle_generation.checked_add(1) != Some(command.bundle_generation)
                {
                    return Err(CredentialHistoryCommandError::OperationMismatch);
                }
                if unsettled.outcome_unknown && !command.recovery_settlement {
                    return Err(CredentialHistoryCommandError::RefreshPending);
                }
                if !has_successor_version(current, bundle) {
                    return Err(CredentialHistoryCommandError::VersionMismatch);
                }
            }
            None => {
                if current.bundle_generation == Some(command.bundle_generation)
                    && current.bundle.as_option() == Some(bundle)
                {
                    return Err(CredentialHistoryCommandError::AlreadyApplied);
                }
                return Err(CredentialHistoryCommandError::OperationMismatch);
            }
        }
        if let Some(authority) = current
            .bundle
            .as_option()
            .and_then(|existing| existing.granted_authority.as_option())
            && let Some(candidate) = bundle.granted_authority.as_option()
            && !authority_is_narrower(candidate, authority)
        {
            return Err(CredentialHistoryCommandError::AuthorityWidened);
        }
        Ok(Decision::event(CredentialRefreshCommitted {
            secret_ref: command.secret_ref.clone(),
            operation_id: command.operation_id.clone(),
            bundle_generation: command.bundle_generation,
            bundle: command.bundle.clone(),
            resource_parent: command.resource_parent.clone(),
            recovery_settlement: command.recovery_settlement,
        }))
    }
}

/// Settles a refresh with a definitive provider rejection.
#[derive(Clone, Debug)]
pub struct RejectRefreshCommand {
    stream_id: String,
    command: RejectRefresh,
}

impl RejectRefreshCommand {
    pub fn new(
        parent: &CredentialResourceParent,
        command: RejectRefresh,
    ) -> Result<Self, CredentialHistoryCommandError> {
        let stream_id = command_stream(
            parent,
            command.resource_parent.as_option(),
            command.secret_ref.as_option(),
        )?;
        require_operation_id(command.operation_id.as_option())?;
        let reason = command
            .reason
            .as_known()
            .ok_or_else(|| invalid("refresh rejection reason is unspecified"))?;
        if !matches!(
            reason,
            RefreshRejectionReason::InvalidGrant
                | RefreshRejectionReason::ProviderRateLimited
                | RefreshRejectionReason::ProviderUnreachable
                | RefreshRejectionReason::ClientAuthenticationRejected
                | RefreshRejectionReason::ProviderRejected
        ) {
            return Err(invalid("refresh rejection reason is not admitted"));
        }
        if (reason == RefreshRejectionReason::ProviderRejected) != command.provider_error.is_some() {
            return Err(invalid("provider_error is present exactly for PROVIDER_REJECTED"));
        }
        if command.retry_after.is_set()
            && !matches!(
                reason,
                RefreshRejectionReason::ProviderRateLimited | RefreshRejectionReason::ProviderUnreachable
            )
        {
            return Err(invalid("retry_after is only carried for a transient reason"));
        }
        Ok(Self { stream_id, command })
    }
}

impl Decider for RejectRefreshCommand {
    type StreamId = str;
    type State = CredentialHistoryState;
    type Event = CredentialHistoryEvent;
    type DecideError = CredentialHistoryCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let command = &command.command;
        let current = state.present().ok_or(CredentialHistoryCommandError::Missing)?;
        require_scope(current, &command.secret_ref, &command.resource_parent)?;
        require_active_live(current)?;
        let unsettled = current
            .unsettled_refresh
            .as_option()
            .ok_or(CredentialHistoryCommandError::OperationMismatch)?;
        if unsettled.outcome_unknown || unsettled.operation_id != command.operation_id {
            return Err(CredentialHistoryCommandError::OperationMismatch);
        }
        let rejected = CredentialRefreshRejected {
            secret_ref: command.secret_ref.clone(),
            operation_id: command.operation_id.clone(),
            reason: command.reason,
            provider_error: command.provider_error,
            retry_after: command.retry_after.clone(),
            resource_parent: command.resource_parent.clone(),
        };
        if command.reason.as_known() == Some(RefreshRejectionReason::InvalidGrant) {
            let invalidated = CredentialInvalidated {
                secret_ref: command.secret_ref.clone(),
                reason: ConnectionHealthReason::InvalidGrant.into(),
                resource_parent: command.resource_parent.clone(),
            };
            Ok(Decision::events(Events::from_first(
                rejected.into(),
                vec![invalidated.into()],
            )))
        } else {
            Ok(Decision::event(rejected))
        }
    }
}

/// Records that a dispatched refresh has no attributable outcome.
#[derive(Clone, Debug)]
pub struct RecordRefreshOutcomeUnknownCommand {
    stream_id: String,
    command: RecordRefreshOutcomeUnknown,
}

impl RecordRefreshOutcomeUnknownCommand {
    pub fn new(
        parent: &CredentialResourceParent,
        command: RecordRefreshOutcomeUnknown,
    ) -> Result<Self, CredentialHistoryCommandError> {
        let stream_id = command_stream(
            parent,
            command.resource_parent.as_option(),
            command.secret_ref.as_option(),
        )?;
        require_operation_id(command.operation_id.as_option())?;
        if command.expected_bundle_generation == 0 || command.fence == 0 {
            return Err(CredentialHistoryCommandError::OperationMismatch);
        }
        Ok(Self { stream_id, command })
    }
}

impl Decider for RecordRefreshOutcomeUnknownCommand {
    type StreamId = str;
    type State = CredentialHistoryState;
    type Event = CredentialHistoryEvent;
    type DecideError = CredentialHistoryCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let command = &command.command;
        let current = state.present().ok_or(CredentialHistoryCommandError::Missing)?;
        require_scope(current, &command.secret_ref, &command.resource_parent)?;
        require_active_live(current)?;
        let unsettled = current
            .unsettled_refresh
            .as_option()
            .ok_or(CredentialHistoryCommandError::OperationMismatch)?;
        if unsettled.operation_id != command.operation_id {
            return Err(CredentialHistoryCommandError::OperationMismatch);
        }
        if command.expected_bundle_generation != unsettled.expected_bundle_generation
            || command.fence != unsettled.fence
        {
            return Err(CredentialHistoryCommandError::OperationMismatch);
        }
        if let Some(observed_at) = command.sender_expiry_observed_at.as_option() {
            let sender_expires_at = unsettled
                .sender_expires_at
                .as_option()
                .ok_or(CredentialHistoryCommandError::OperationMismatch)?;
            if !observed_at_or_after(observed_at, sender_expires_at) {
                return Err(CredentialHistoryCommandError::SenderActive);
            }
        }
        if unsettled.outcome_unknown {
            return Err(CredentialHistoryCommandError::AlreadyApplied);
        }
        Ok(Decision::event(CredentialRefreshOutcomeUnknown {
            secret_ref: command.secret_ref.clone(),
            operation_id: command.operation_id.clone(),
            expected_bundle_generation: command.expected_bundle_generation,
            fence: command.fence,
            resource_parent: command.resource_parent.clone(),
        }))
    }
}

/// Invalidates a live token set for a custody-decided reason.
#[derive(Clone, Debug)]
pub struct InvalidateCredentialCommand {
    stream_id: String,
    secret_ref: SecretRef,
    resource_parent: CredentialResourceParent,
    reason: ConnectionHealthReason,
}

impl InvalidateCredentialCommand {
    pub fn new(
        parent: &CredentialResourceParent,
        command: InvalidateCredential,
    ) -> Result<Self, CredentialHistoryCommandError> {
        let stream_id = command_stream(
            parent,
            command.resource_parent.as_option(),
            command.secret_ref.as_option(),
        )?;
        let reason = command
            .reason
            .as_known()
            .ok_or_else(|| invalid("invalidation reason is unspecified"))?;
        if !matches!(
            reason,
            ConnectionHealthReason::RefreshOutcomeLost
                | ConnectionHealthReason::CustodyRestored
                | ConnectionHealthReason::CustodyKeyDestroyed
                | ConnectionHealthReason::CustodyKeyLost
                | ConnectionHealthReason::RefreshTokenLapsed
                | ConnectionHealthReason::AuthorityWidened
        ) {
            return Err(invalid("invalidation reason is not a custody reason"));
        }
        Ok(Self {
            stream_id,
            secret_ref: command.secret_ref.into_option().ok_or_else(missing_field)?,
            resource_parent: command.resource_parent.into_option().ok_or_else(missing_field)?,
            reason,
        })
    }
}

impl Decider for InvalidateCredentialCommand {
    type StreamId = str;
    type State = CredentialHistoryState;
    type Event = CredentialHistoryEvent;
    type DecideError = CredentialHistoryCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let reason = command.reason;
        let current = state.present().ok_or(CredentialHistoryCommandError::Missing)?;
        require_scope(current, &command.secret_ref, &command.resource_parent)?;
        if current.kind.as_known() != Some(CredentialKind::OauthTokenSet) {
            return Err(CredentialHistoryCommandError::NotActive);
        }
        match current.lifecycle.as_known() {
            Some(CredentialLifecycle::Revoked | CredentialLifecycle::Destroyed | CredentialLifecycle::Retired) => {
                return Err(CredentialHistoryCommandError::Terminal);
            }
            Some(CredentialLifecycle::Active | CredentialLifecycle::Unusable) => {}
            _ => return Err(CredentialHistoryCommandError::NotActive),
        }
        let needs_debt = matches!(
            reason,
            ConnectionHealthReason::RefreshOutcomeLost
                | ConnectionHealthReason::CustodyKeyDestroyed
                | ConnectionHealthReason::CustodyKeyLost
                | ConnectionHealthReason::AuthorityWidened
        ) && !current
            .open_cleanup_debt
            .iter()
            .any(|kind| kind.as_known() == Some(CleanupObligationKind::ProviderRevokeResidual));
        if current.lifecycle.as_known() == Some(CredentialLifecycle::Unusable)
            && current
                .invalidation_reason
                .as_ref()
                .and_then(|existing| existing.as_known())
                == Some(reason)
            && !needs_debt
        {
            return Err(CredentialHistoryCommandError::AlreadyApplied);
        }
        let invalidated = CredentialInvalidated {
            secret_ref: buffa::MessageField::some(command.secret_ref.clone()),
            reason: reason.into(),
            resource_parent: buffa::MessageField::some(command.resource_parent.clone()),
        };
        if needs_debt {
            let debt = CredentialCleanupDebtRecorded {
                secret_ref: buffa::MessageField::some(command.secret_ref.clone()),
                kind: CleanupObligationKind::ProviderRevokeResidual.into(),
                resource_parent: buffa::MessageField::some(command.resource_parent.clone()),
            };
            Ok(Decision::events(Events::from_first(
                invalidated.into(),
                vec![debt.into()],
            )))
        } else {
            Ok(Decision::event(invalidated))
        }
    }
}

/// Stops refresh and resolve for a credential.
#[derive(Clone, Debug)]
pub struct RevokeCredentialCommand {
    stream_id: String,
    command: RevokeCredential,
}

impl RevokeCredentialCommand {
    pub fn new(
        parent: &CredentialResourceParent,
        command: RevokeCredential,
    ) -> Result<Self, CredentialHistoryCommandError> {
        let stream_id = command_stream(
            parent,
            command.resource_parent.as_option(),
            command.secret_ref.as_option(),
        )?;
        Ok(Self { stream_id, command })
    }
}

impl Decider for RevokeCredentialCommand {
    type StreamId = str;
    type State = CredentialHistoryState;
    type Event = CredentialHistoryEvent;
    type DecideError = CredentialHistoryCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let command = &command.command;
        let current = state.present().ok_or(CredentialHistoryCommandError::Missing)?;
        require_scope(current, &command.secret_ref, &command.resource_parent)?;
        match current.lifecycle.as_known() {
            Some(CredentialLifecycle::Revoked) => {
                return Err(CredentialHistoryCommandError::AlreadyApplied);
            }
            Some(CredentialLifecycle::Active | CredentialLifecycle::Unusable) => {}
            Some(CredentialLifecycle::Destroyed | CredentialLifecycle::Retired) => {
                return Err(CredentialHistoryCommandError::Terminal);
            }
            _ => return Err(CredentialHistoryCommandError::NotActive),
        }
        Ok(Decision::event(CredentialRevoked {
            secret_ref: command.secret_ref.clone(),
            resource_parent: command.resource_parent.clone(),
        }))
    }
}

/// Records a durable cleanup obligation.
#[derive(Clone, Debug)]
pub struct RecordCredentialCleanupDebtCommand {
    stream_id: String,
    secret_ref: SecretRef,
    resource_parent: CredentialResourceParent,
    kind: CleanupObligationKind,
}

impl RecordCredentialCleanupDebtCommand {
    pub fn new(
        parent: &CredentialResourceParent,
        command: RecordCredentialCleanupDebt,
    ) -> Result<Self, CredentialHistoryCommandError> {
        let stream_id = command_stream(
            parent,
            command.resource_parent.as_option(),
            command.secret_ref.as_option(),
        )?;
        let kind = command
            .kind
            .as_known()
            .ok_or_else(|| invalid("cleanup obligation kind is unspecified"))?;
        if !matches!(
            kind,
            CleanupObligationKind::ProviderRevokeResidual
                | CleanupObligationKind::MaterialUndestroyed
                | CleanupObligationKind::DiscardedBundle
        ) {
            return Err(invalid("cleanup obligation kind is not custody-owned"));
        }
        Ok(Self {
            stream_id,
            secret_ref: command.secret_ref.into_option().ok_or_else(missing_field)?,
            resource_parent: command.resource_parent.into_option().ok_or_else(missing_field)?,
            kind,
        })
    }
}

impl Decider for RecordCredentialCleanupDebtCommand {
    type StreamId = str;
    type State = CredentialHistoryState;
    type Event = CredentialHistoryEvent;
    type DecideError = CredentialHistoryCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let kind = command.kind;
        let current = state.present().ok_or(CredentialHistoryCommandError::Missing)?;
        require_scope(current, &command.secret_ref, &command.resource_parent)?;
        if current.lifecycle.as_known() == Some(CredentialLifecycle::Destroyed) {
            return Err(CredentialHistoryCommandError::Terminal);
        }
        if current
            .open_cleanup_debt
            .iter()
            .any(|existing| existing.as_known() == Some(kind))
        {
            return Err(CredentialHistoryCommandError::AlreadyApplied);
        }
        Ok(Decision::event(CredentialCleanupDebtRecorded {
            secret_ref: buffa::MessageField::some(command.secret_ref.clone()),
            kind: kind.into(),
            resource_parent: buffa::MessageField::some(command.resource_parent.clone()),
        }))
    }
}
