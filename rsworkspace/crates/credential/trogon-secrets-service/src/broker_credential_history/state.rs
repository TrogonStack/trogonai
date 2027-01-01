use std::collections::BTreeSet;
use std::convert::Infallible;

use buffa::MessageField;
use trogon_decider::{Evolve, Terminal, TerminalCheck};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    CleanupObligationKind, ConnectionHealthReason, CredentialOperationId, CredentialResourceParent, GrantedAuthority,
    ProjectResourceParent, ProviderAppRef, credential_resource_parent, provider_app_parent,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_credentials_proto::state::v1alpha1::{Credential, State, UnsettledRefresh, state as state_oneof};
use trogonai_secrets_credentials_proto::v1alpha1::{
    CredentialCleanupDebtRecorded, CredentialConnectionSubject, CredentialEstablished, CredentialInvalidated,
    CredentialKind, CredentialLifecycle, CredentialMaterialDestroyed, CredentialMaterialRotated,
    CredentialProviderRevokeSettled, CredentialPurpose, CredentialRefreshCommitted, CredentialRefreshDispatched,
    CredentialRefreshOutcomeUnknown, CredentialRefreshRejected, CredentialResealed, CredentialRevoked,
    CredentialSubject, CredentialTokenSetPromoted, RefreshRejectionReason, RefreshTrigger, TokenBundle,
    credential_subject,
};

use super::codec::CredentialHistoryEvent;
use super::error::CredentialHistoryEvolveError;

/// The folded `secrets/credentials` state of one SecretRef.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CredentialHistoryState(State);

impl CredentialHistoryState {
    /// Returns the present credential, if the stream has a genesis event.
    pub fn present(&self) -> Option<&Credential> {
        match self.0.state.as_ref() {
            Some(state_oneof::State::Present(credential)) => Some(credential),
            _ => None,
        }
    }

    /// Query adapters exercise malformed stored records as well as valid ones.
    #[cfg(test)]
    pub(crate) fn from_query_fixture(credential: Credential) -> Self {
        let mut state = Self::default();
        state.replace(credential);
        state
    }

    fn present_mut(&mut self) -> Option<&mut Credential> {
        match self.0.state.as_mut() {
            Some(state_oneof::State::Present(credential)) => Some(credential),
            _ => None,
        }
    }

    /// Consumes the state and returns the present credential.
    pub fn into_present(self) -> Option<Credential> {
        match self.0.state {
            Some(state_oneof::State::Present(credential)) => Some(*credential),
            _ => None,
        }
    }

    /// Returns whether the stream has no genesis event.
    pub fn is_missing(&self) -> bool {
        self.present().is_none()
    }

    fn replace(&mut self, credential: Credential) {
        self.0.state = Some(state_oneof::State::Present(Box::new(credential)));
    }
}

fn missing_field() -> CredentialHistoryEvolveError {
    CredentialHistoryEvolveError::MissingField
}

fn invalid(message: impl Into<String>) -> CredentialHistoryEvolveError {
    CredentialHistoryEvolveError::Invalid(message.into())
}

fn valid_secret_ref(secret_ref: &SecretRef) -> bool {
    secret_ref.id.len() == 43
        && secret_ref
            .id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn valid_resource_parent(parent: &CredentialResourceParent) -> bool {
    match parent.scope.as_ref() {
        Some(credential_resource_parent::Scope::Platform(_)) => true,
        Some(credential_resource_parent::Scope::Project(project)) => project
            .project_id
            .as_option()
            .is_some_and(|project_id| !project_id.value.is_empty()),
        None => false,
    }
}

pub(crate) fn provider_app_credential_parent(app: &ProviderAppRef) -> Option<CredentialResourceParent> {
    let parent = app.resource_parent.as_option()?;
    let scope = match parent.scope.as_ref()? {
        provider_app_parent::Scope::Platform(platform) => credential_resource_parent::Scope::Platform(platform.clone()),
        provider_app_parent::Scope::Project(project) => credential_resource_parent::Scope::Project(project.clone()),
    };
    Some(CredentialResourceParent { scope: Some(scope) })
}

fn require_secret_ref(secret_ref: Option<&SecretRef>) -> Result<&SecretRef, CredentialHistoryEvolveError> {
    let secret_ref = secret_ref.ok_or_else(missing_field)?;
    if !valid_secret_ref(secret_ref) {
        return Err(invalid("secret_ref is not a 43 character base64url identifier"));
    }
    Ok(secret_ref)
}

fn require_resource_parent(
    parent: Option<&CredentialResourceParent>,
) -> Result<&CredentialResourceParent, CredentialHistoryEvolveError> {
    let parent = parent.ok_or_else(missing_field)?;
    if !valid_resource_parent(parent) {
        return Err(invalid("resource_parent is not a project or platform container"));
    }
    Ok(parent)
}

fn require_operation_id(
    operation_id: Option<&CredentialOperationId>,
) -> Result<&CredentialOperationId, CredentialHistoryEvolveError> {
    let operation_id = operation_id.ok_or_else(missing_field)?;
    if operation_id.value.is_empty() {
        return Err(invalid("operation_id is empty"));
    }
    Ok(operation_id)
}

fn require_token_bundle(bundle: Option<&TokenBundle>) -> Result<&TokenBundle, CredentialHistoryEvolveError> {
    let bundle = bundle.ok_or_else(missing_field)?;
    let version = bundle.secret_version_ref.as_option().ok_or_else(missing_field)?;
    let secret = require_secret_ref(version.secret.as_option())?;
    if version.version == 0 {
        return Err(invalid("bundle secret_version_ref version is zero"));
    }
    let authority = bundle.granted_authority.as_option().ok_or_else(missing_field)?;
    if authority.evidence.as_known().is_none()
        || authority.evidence.as_known()
            == Some(trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ScopeEvidence::Unspecified)
    {
        return Err(invalid("bundle granted_authority evidence is unspecified"));
    }
    let expiry = bundle.access_expiry.as_option().ok_or_else(missing_field)?;
    if expiry.evidence.is_none() {
        return Err(invalid("bundle access_expiry evidence is missing"));
    }
    let _ = secret;
    Ok(bundle)
}

pub(super) fn valid_sender_expiry(expiry: &buffa_types::google::protobuf::Timestamp) -> bool {
    expiry.seconds > 0 && (0..1_000_000_000).contains(&expiry.nanos)
}

pub(super) fn has_successor_version(current: &Credential, bundle: &TokenBundle) -> bool {
    let Some((stored, candidate)) = current
        .current_version
        .as_option()
        .zip(bundle.secret_version_ref.as_option())
    else {
        return false;
    };
    stored.version.checked_add(1) == Some(candidate.version)
}

fn require_live_token_set(credential: &Credential) -> Result<(), CredentialHistoryEvolveError> {
    if credential.kind.as_known() != Some(CredentialKind::OauthTokenSet)
        || credential.purpose.as_known() != Some(CredentialPurpose::Live)
        || credential.lifecycle.as_known() != Some(CredentialLifecycle::Active)
    {
        return Err(CredentialHistoryEvolveError::InvalidTransition);
    }
    Ok(())
}

fn require_reconnectable(credential: &Credential) -> Result<(), CredentialHistoryEvolveError> {
    if credential.kind.as_known() != Some(CredentialKind::OauthTokenSet)
        || credential.purpose.as_known() != Some(CredentialPurpose::Live)
        || !matches!(
            credential.lifecycle.as_known(),
            Some(CredentialLifecycle::Active | CredentialLifecycle::Unusable)
        )
    {
        return Err(CredentialHistoryEvolveError::InvalidTransition);
    }
    Ok(())
}

fn require_scope(
    credential: &Credential,
    secret_ref: &SecretRef,
    parent: &CredentialResourceParent,
) -> Result<(), CredentialHistoryEvolveError> {
    if credential.secret_ref.as_option() != Some(secret_ref) || credential.resource_parent.as_option() != Some(parent) {
        return Err(CredentialHistoryEvolveError::ScopeMismatch);
    }
    Ok(())
}

fn require_project_parent(
    parent: &CredentialResourceParent,
) -> Result<&ProjectResourceParent, CredentialHistoryEvolveError> {
    match parent.scope.as_ref() {
        Some(credential_resource_parent::Scope::Project(project)) => Ok(project),
        _ => Err(invalid("a live token set requires a project resource parent")),
    }
}

fn authority_is_subset(candidate: &GrantedAuthority, current: &GrantedAuthority) -> bool {
    let current_scopes: BTreeSet<&str> = current.scopes.iter().map(|scope| scope.value.as_str()).collect();
    let current_resources: BTreeSet<&str> = current
        .resource_refs
        .iter()
        .map(|resource| resource.value.as_str())
        .collect();
    candidate
        .scopes
        .iter()
        .all(|scope| current_scopes.contains(scope.value.as_str()))
        && candidate
            .resource_refs
            .iter()
            .all(|resource| current_resources.contains(resource.value.as_str()))
}

impl Terminal for CredentialHistoryState {
    type Outcome = Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        // Provider revocation can still settle after the material is destroyed.
        None
    }
}

impl Evolve<CredentialHistoryEvent> for CredentialHistoryState {
    type Error = CredentialHistoryEvolveError;

    fn evolve(mut self, event: &CredentialHistoryEvent) -> Result<Self, Self::Error> {
        let payload = event
            .as_proto()
            .event
            .as_ref()
            .ok_or(CredentialHistoryEvolveError::MissingEvent)?;
        match payload {
            trogonai_secrets_credentials_proto::v1alpha1::credential_event::Event::Established(event) => {
                self.apply_established(event)
            }
            trogonai_secrets_credentials_proto::v1alpha1::credential_event::Event::MaterialRotated(event) => {
                self.apply_material_rotated(event)
            }
            trogonai_secrets_credentials_proto::v1alpha1::credential_event::Event::TokenSetPromoted(event) => {
                self.apply_token_set_promoted(event)
            }
            trogonai_secrets_credentials_proto::v1alpha1::credential_event::Event::RefreshDispatched(event) => {
                self.apply_refresh_dispatched(event)
            }
            trogonai_secrets_credentials_proto::v1alpha1::credential_event::Event::RefreshCommitted(event) => {
                self.apply_refresh_committed(event)
            }
            trogonai_secrets_credentials_proto::v1alpha1::credential_event::Event::RefreshRejected(event) => {
                self.apply_refresh_rejected(event)
            }
            trogonai_secrets_credentials_proto::v1alpha1::credential_event::Event::RefreshOutcomeUnknown(event) => {
                self.apply_refresh_outcome_unknown(event)
            }
            trogonai_secrets_credentials_proto::v1alpha1::credential_event::Event::Invalidated(event) => {
                self.apply_invalidated(event)
            }
            trogonai_secrets_credentials_proto::v1alpha1::credential_event::Event::Revoked(event) => {
                self.apply_revoked(event)
            }
            trogonai_secrets_credentials_proto::v1alpha1::credential_event::Event::ProviderRevokeSettled(event) => {
                self.apply_provider_revoke_settled(event)
            }
            trogonai_secrets_credentials_proto::v1alpha1::credential_event::Event::MaterialDestroyed(event) => {
                self.apply_material_destroyed(event)
            }
            trogonai_secrets_credentials_proto::v1alpha1::credential_event::Event::CleanupDebtRecorded(event) => {
                self.apply_cleanup_debt_recorded(event)
            }
            trogonai_secrets_credentials_proto::v1alpha1::credential_event::Event::Resealed(event) => {
                self.apply_resealed(event)
            }
            trogonai_secrets_credentials_proto::v1alpha1::credential_event::Event::BundleStaged(_)
            | trogonai_secrets_credentials_proto::v1alpha1::credential_event::Event::StagePromoted(_)
            | trogonai_secrets_credentials_proto::v1alpha1::credential_event::Event::StageDiscarded(_)
            | trogonai_secrets_credentials_proto::v1alpha1::credential_event::Event::StagePromotionProtected(_) => {
                Err(CredentialHistoryEvolveError::UnsupportedEvent)
            }
        }
    }
}

impl CredentialHistoryState {
    fn apply_established(&mut self, event: &CredentialEstablished) -> Result<Self, CredentialHistoryEvolveError> {
        let secret_ref = require_secret_ref(event.secret_ref.as_option())?;
        let parent = require_resource_parent(event.resource_parent.as_option())?;
        let version = event.secret_version_ref.as_option().ok_or_else(missing_field)?;
        let kind = event
            .kind
            .as_known()
            .ok_or_else(|| invalid("credential kind is unknown"))?;
        if !self.is_missing() {
            return Err(CredentialHistoryEvolveError::AlreadyStarted);
        }
        if version.version != 1 || matches!(kind, CredentialKind::Unspecified | CredentialKind::OauthTokenSet) {
            return Err(CredentialHistoryEvolveError::InvalidTransition);
        }
        if version.secret.as_option() != Some(secret_ref) {
            return Err(CredentialHistoryEvolveError::ScopeMismatch);
        }
        let subject = event.subject.as_option().ok_or_else(missing_field)?;
        let app_material = matches!(
            kind,
            CredentialKind::ClientSecret | CredentialKind::RegistrationAccessToken | CredentialKind::PrivateKey
        );
        match subject.subject.as_ref() {
            Some(credential_subject::Subject::ProviderApp(app))
                if app_material
                    && app.provider_app_id.as_option().is_some_and(|id| !id.value.is_empty())
                    && provider_app_credential_parent(app).as_ref() == Some(parent) => {}
            Some(credential_subject::Subject::ConnectionRef(connection))
                if !app_material
                    && connection
                        .connection_id
                        .as_option()
                        .is_some_and(|id| !id.value.is_empty())
                    && matches!(
                        parent.scope.as_ref(),
                        Some(credential_resource_parent::Scope::Project(project))
                            if connection.resource_parent.as_option() == Some(project.as_ref())
                    ) => {}
            _ => return Err(CredentialHistoryEvolveError::ScopeMismatch),
        }
        self.replace(Credential {
            secret_ref: event.secret_ref.clone(),
            kind: event.kind,
            purpose: CredentialPurpose::Live.into(),
            subject: event.subject.clone(),
            lifecycle: CredentialLifecycle::Active.into(),
            current_version: event.secret_version_ref.clone(),
            resource_parent: event.resource_parent.clone(),
            ..Default::default()
        });
        Ok(self.clone())
    }

    fn apply_material_rotated(
        &mut self,
        event: &CredentialMaterialRotated,
    ) -> Result<Self, CredentialHistoryEvolveError> {
        let secret_ref = require_secret_ref(event.secret_ref.as_option())?;
        let parent = require_resource_parent(event.resource_parent.as_option())?;
        let version = event.secret_version_ref.as_option().ok_or_else(missing_field)?;
        let current = self.present_mut().ok_or(CredentialHistoryEvolveError::MissingGenesis)?;
        require_scope(current, secret_ref, parent)?;
        if version.secret.as_option() != Some(secret_ref) {
            return Err(CredentialHistoryEvolveError::ScopeMismatch);
        }
        let current_version = current.current_version.as_option().ok_or_else(missing_field)?;
        if current.kind.as_known() == Some(CredentialKind::OauthTokenSet)
            || current.lifecycle.as_known() != Some(CredentialLifecycle::Active)
            || version.version <= current_version.version
        {
            return Err(CredentialHistoryEvolveError::InvalidTransition);
        }
        current.current_version = event.secret_version_ref.clone();
        Ok(self.clone())
    }

    fn apply_token_set_promoted(
        &mut self,
        event: &CredentialTokenSetPromoted,
    ) -> Result<Self, CredentialHistoryEvolveError> {
        let secret_ref = require_secret_ref(event.secret_ref.as_option())?;
        let parent = require_resource_parent(event.resource_parent.as_option())?;
        let project = require_project_parent(parent)?;
        if event.bundle_generation == 0 {
            return Err(invalid("bundle_generation is zero"));
        }
        let bundle = require_token_bundle(event.bundle.as_option())?;
        if bundle
            .secret_version_ref
            .as_option()
            .and_then(|version| version.secret.as_option())
            != Some(secret_ref)
        {
            return Err(CredentialHistoryEvolveError::ScopeMismatch);
        }
        let connection_id = event.connection_id.as_option().ok_or_else(missing_field)?;
        if connection_id.value.is_empty() {
            return Err(invalid("connection_id is empty"));
        }
        let attempt_ref = event.attempt_ref.as_option().ok_or_else(missing_field)?;
        let staged_secret_ref = require_secret_ref(event.staged_secret_ref.as_option())?;
        let protection = event.promotion_protection.as_option().ok_or_else(missing_field)?;
        let binding = protection.binding.as_option().ok_or_else(missing_field)?;
        if protection.stage_stream_revision == 0
            || binding.attempt_ref.as_option() != Some(attempt_ref)
            || binding
                .staged_bundle_ref
                .as_option()
                .and_then(|staged| staged.secret.as_option())
                != Some(staged_secret_ref)
            || binding.connection_id.as_option() != Some(connection_id)
            || attempt_ref.resource_parent.as_option() != Some(project)
        {
            return Err(CredentialHistoryEvolveError::InvalidTransition);
        }
        if staged_secret_ref == secret_ref {
            return Err(invalid("staged and live SecretRefs must differ"));
        }
        let subject = CredentialSubject {
            subject: Some(credential_subject::Subject::ConnectionRef(Box::new(
                CredentialConnectionSubject {
                    resource_parent: MessageField::some(project.clone()),
                    connection_id: event.connection_id.clone(),
                },
            ))),
        };
        match self.present() {
            None => {
                if event.bundle_generation != 1 {
                    return Err(invalid("a fresh live token set starts at generation 1"));
                }
                self.replace(Credential {
                    secret_ref: MessageField::some(secret_ref.clone()),
                    kind: CredentialKind::OauthTokenSet.into(),
                    purpose: CredentialPurpose::Live.into(),
                    subject: MessageField::some(subject),
                    lifecycle: CredentialLifecycle::Active.into(),
                    current_version: bundle.secret_version_ref.clone(),
                    bundle_generation: Some(1),
                    bundle: event.bundle.clone(),
                    last_fence: Some(0),
                    unsettled_refresh: MessageField::default(),
                    invalidation_reason: None,
                    provider_revoke_outcome: None,
                    stage_expires_at: MessageField::default(),
                    open_cleanup_debt: Vec::new(),
                    resource_parent: MessageField::some(parent.clone()),
                    stage_promotion_binding: MessageField::default(),
                });
            }
            Some(current) => {
                require_scope(current, secret_ref, parent)?;
                require_reconnectable(current)?;
                if current.unsettled_refresh.is_set() {
                    return Err(CredentialHistoryEvolveError::InvalidTransition);
                }
                let current_generation = current.bundle_generation.unwrap_or_default();
                if event.bundle_generation == current_generation && current.bundle.as_option() == Some(bundle) {
                    return Ok(self.clone());
                }
                if current_generation.checked_add(1) != Some(event.bundle_generation) {
                    return Err(invalid("reconnect must advance the bundle generation by one"));
                }
                let mut next = current.clone();
                next.subject = MessageField::some(subject);
                next.lifecycle = CredentialLifecycle::Active.into();
                next.current_version = bundle.secret_version_ref.clone();
                next.bundle_generation = Some(event.bundle_generation);
                next.bundle = event.bundle.clone();
                next.invalidation_reason = None;
                self.replace(next);
            }
        }
        Ok(self.clone())
    }

    fn apply_refresh_dispatched(
        &mut self,
        event: &CredentialRefreshDispatched,
    ) -> Result<Self, CredentialHistoryEvolveError> {
        let secret_ref = require_secret_ref(event.secret_ref.as_option())?;
        let parent = require_resource_parent(event.resource_parent.as_option())?;
        require_operation_id(event.operation_id.as_option())?;
        if event.expected_bundle_generation == 0 || event.fence == 0 {
            return Err(invalid("refresh generation and fence must be positive"));
        }
        let trigger = event
            .trigger
            .as_known()
            .ok_or_else(|| invalid("refresh trigger is unspecified"))?;
        // Dispatches written before sender expiry was introduced have no deadline.
        if let Some(expiry) = event.sender_expires_at.as_option()
            && !valid_sender_expiry(expiry)
        {
            return Err(invalid("sender expiry is invalid"));
        }
        let redispatch = event.redispatch.as_option();
        if (trigger == RefreshTrigger::Recovery) != redispatch.is_some() {
            return Err(invalid("redispatch is present exactly for a recovery trigger"));
        }
        let current = self.present_mut().ok_or(CredentialHistoryEvolveError::MissingGenesis)?;
        require_scope(current, secret_ref, parent)?;
        require_live_token_set(current)?;
        if event.expected_bundle_generation != current.bundle_generation.unwrap_or_default() {
            return Err(CredentialHistoryEvolveError::InvalidTransition);
        }
        if event.fence <= current.last_fence.unwrap_or_default() {
            return Err(invalid("refresh fence is not monotonic"));
        }
        let operation_id = event.operation_id.as_option().cloned().ok_or_else(missing_field)?;
        match current.unsettled_refresh.as_option() {
            Some(unsettled) => {
                let redispatch = redispatch.ok_or(CredentialHistoryEvolveError::InvalidTransition)?;
                let evidence = redispatch
                    .evidence
                    .as_known()
                    .ok_or_else(|| invalid("redispatch evidence is unspecified"))?;
                let superseded = redispatch
                    .superseded_operation_id
                    .as_option()
                    .ok_or_else(missing_field)?;
                if trigger != RefreshTrigger::Recovery
                    || !unsettled.outcome_unknown
                    || superseded == &operation_id
                    || Some(superseded) != unsettled.operation_id.as_option()
                    || evidence == trogonai_secrets_credentials_proto::v1alpha1::RedispatchEvidence::Unspecified
                {
                    return Err(CredentialHistoryEvolveError::InvalidTransition);
                }
            }
            None => {
                if trigger == RefreshTrigger::Recovery {
                    return Err(CredentialHistoryEvolveError::InvalidTransition);
                }
            }
        }
        current.last_fence = Some(event.fence);
        current.unsettled_refresh = MessageField::some(UnsettledRefresh {
            operation_id: MessageField::some(operation_id),
            expected_bundle_generation: event.expected_bundle_generation,
            fence: event.fence,
            trigger: event.trigger,
            outcome_unknown: false,
            sender_expires_at: event.sender_expires_at.clone(),
        });
        Ok(self.clone())
    }

    fn apply_refresh_committed(
        &mut self,
        event: &CredentialRefreshCommitted,
    ) -> Result<Self, CredentialHistoryEvolveError> {
        let secret_ref = require_secret_ref(event.secret_ref.as_option())?;
        let parent = require_resource_parent(event.resource_parent.as_option())?;
        let operation_id = require_operation_id(event.operation_id.as_option())?;
        if event.bundle_generation <= 1 {
            return Err(invalid("committed bundle generation must be greater than one"));
        }
        let bundle = require_token_bundle(event.bundle.as_option())?;
        if bundle
            .secret_version_ref
            .as_option()
            .and_then(|version| version.secret.as_option())
            != Some(secret_ref)
        {
            return Err(CredentialHistoryEvolveError::ScopeMismatch);
        }
        let current = self.present_mut().ok_or(CredentialHistoryEvolveError::MissingGenesis)?;
        require_scope(current, secret_ref, parent)?;
        require_live_token_set(current)?;
        if let Some(unsettled) = current.unsettled_refresh.as_option() {
            if unsettled.operation_id.as_option() != Some(operation_id)
                || unsettled.expected_bundle_generation.checked_add(1) != Some(event.bundle_generation)
                || !has_successor_version(current, bundle)
            {
                return Err(CredentialHistoryEvolveError::InvalidTransition);
            }
            if unsettled.outcome_unknown
                && !event.recovery_settlement
                // Pre-expiry histories used the same commit event for sender and recovery.
                && unsettled.sender_expires_at.is_set()
            {
                return Err(CredentialHistoryEvolveError::InvalidTransition);
            }
        } else if current.bundle_generation == Some(event.bundle_generation)
            && current.bundle.as_option() == Some(bundle)
        {
            return Ok(self.clone());
        } else {
            return Err(CredentialHistoryEvolveError::InvalidTransition);
        }
        if let Some(authority) = current
            .bundle
            .as_option()
            .and_then(|existing| existing.granted_authority.as_option())
            && let Some(candidate) = bundle.granted_authority.as_option()
            && !authority_is_subset(candidate, authority)
        {
            return Err(invalid("candidate authority is wider than the committed authority"));
        }
        current.current_version = bundle.secret_version_ref.clone();
        current.bundle_generation = Some(event.bundle_generation);
        current.bundle = event.bundle.clone();
        current.unsettled_refresh = MessageField::default();
        Ok(self.clone())
    }

    fn apply_refresh_rejected(
        &mut self,
        event: &CredentialRefreshRejected,
    ) -> Result<Self, CredentialHistoryEvolveError> {
        let secret_ref = require_secret_ref(event.secret_ref.as_option())?;
        let parent = require_resource_parent(event.resource_parent.as_option())?;
        let operation_id = require_operation_id(event.operation_id.as_option())?;
        let reason = event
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
        if (reason == RefreshRejectionReason::ProviderRejected) != event.provider_error.is_some() {
            return Err(invalid("provider_error is present exactly for PROVIDER_REJECTED"));
        }
        if event.retry_after.is_set()
            && !matches!(
                reason,
                RefreshRejectionReason::ProviderRateLimited | RefreshRejectionReason::ProviderUnreachable
            )
        {
            return Err(invalid("retry_after is only carried for a transient reason"));
        }
        let current = self.present_mut().ok_or(CredentialHistoryEvolveError::MissingGenesis)?;
        require_scope(current, secret_ref, parent)?;
        require_live_token_set(current)?;
        let unsettled = current
            .unsettled_refresh
            .as_option()
            .ok_or(CredentialHistoryEvolveError::InvalidTransition)?;
        if unsettled.outcome_unknown || unsettled.operation_id.as_option() != Some(operation_id) {
            return Err(CredentialHistoryEvolveError::InvalidTransition);
        }
        current.unsettled_refresh = MessageField::default();
        Ok(self.clone())
    }

    fn apply_refresh_outcome_unknown(
        &mut self,
        event: &CredentialRefreshOutcomeUnknown,
    ) -> Result<Self, CredentialHistoryEvolveError> {
        let secret_ref = require_secret_ref(event.secret_ref.as_option())?;
        let parent = require_resource_parent(event.resource_parent.as_option())?;
        let operation_id = require_operation_id(event.operation_id.as_option())?;
        let current = self.present_mut().ok_or(CredentialHistoryEvolveError::MissingGenesis)?;
        require_scope(current, secret_ref, parent)?;
        require_live_token_set(current)?;
        let unsettled = current
            .unsettled_refresh
            .as_option()
            .ok_or(CredentialHistoryEvolveError::InvalidTransition)?;
        if unsettled.operation_id.as_option() != Some(operation_id) {
            return Err(CredentialHistoryEvolveError::InvalidTransition);
        }
        if (event.expected_bundle_generation != 0 || event.fence != 0)
            && (event.expected_bundle_generation != unsettled.expected_bundle_generation
                || event.fence != unsettled.fence)
        {
            return Err(CredentialHistoryEvolveError::InvalidTransition);
        }
        if unsettled.outcome_unknown {
            return Ok(self.clone());
        }
        let mut next = unsettled.clone();
        next.outcome_unknown = true;
        current.unsettled_refresh = MessageField::some(next);
        Ok(self.clone())
    }

    fn apply_invalidated(&mut self, event: &CredentialInvalidated) -> Result<Self, CredentialHistoryEvolveError> {
        let secret_ref = require_secret_ref(event.secret_ref.as_option())?;
        let parent = require_resource_parent(event.resource_parent.as_option())?;
        let reason = event
            .reason
            .as_known()
            .ok_or_else(|| invalid("invalidation reason is unspecified"))?;
        if !matches!(
            reason,
            ConnectionHealthReason::InvalidGrant
                | ConnectionHealthReason::RefreshOutcomeLost
                | ConnectionHealthReason::CustodyRestored
                | ConnectionHealthReason::CustodyKeyDestroyed
                | ConnectionHealthReason::CustodyKeyLost
                | ConnectionHealthReason::RefreshTokenLapsed
                | ConnectionHealthReason::AuthorityWidened
        ) {
            return Err(invalid("invalidation reason is not a custody reason"));
        }
        let current = self.present_mut().ok_or(CredentialHistoryEvolveError::MissingGenesis)?;
        require_scope(current, secret_ref, parent)?;
        if current.kind.as_known() != Some(CredentialKind::OauthTokenSet)
            || !matches!(
                current.lifecycle.as_known(),
                Some(CredentialLifecycle::Active | CredentialLifecycle::Unusable)
            )
        {
            return Err(CredentialHistoryEvolveError::InvalidTransition);
        }
        current.lifecycle = CredentialLifecycle::Unusable.into();
        current.invalidation_reason = Some(reason.into());
        current.unsettled_refresh = MessageField::default();
        Ok(self.clone())
    }

    fn apply_revoked(&mut self, event: &CredentialRevoked) -> Result<Self, CredentialHistoryEvolveError> {
        let secret_ref = require_secret_ref(event.secret_ref.as_option())?;
        let parent = require_resource_parent(event.resource_parent.as_option())?;
        let current = self.present_mut().ok_or(CredentialHistoryEvolveError::MissingGenesis)?;
        require_scope(current, secret_ref, parent)?;
        match current.lifecycle.as_known() {
            Some(CredentialLifecycle::Revoked) => return Ok(self.clone()),
            Some(CredentialLifecycle::Active | CredentialLifecycle::Unusable) => {}
            _ => return Err(CredentialHistoryEvolveError::InvalidTransition),
        }
        current.lifecycle = CredentialLifecycle::Revoked.into();
        current.unsettled_refresh = MessageField::default();
        Ok(self.clone())
    }

    fn apply_provider_revoke_settled(
        &mut self,
        event: &CredentialProviderRevokeSettled,
    ) -> Result<Self, CredentialHistoryEvolveError> {
        let secret_ref = require_secret_ref(event.secret_ref.as_option())?;
        let parent = require_resource_parent(event.resource_parent.as_option())?;
        let outcome = event
            .outcome
            .as_known()
            .ok_or_else(|| invalid("provider revoke outcome is unspecified"))?;
        let current = self.present_mut().ok_or(CredentialHistoryEvolveError::MissingGenesis)?;
        require_scope(current, secret_ref, parent)?;
        if current.kind.as_known() != Some(CredentialKind::OauthTokenSet)
            || current.purpose.as_known() != Some(CredentialPurpose::Live)
            || !matches!(
                current.lifecycle.as_known(),
                Some(CredentialLifecycle::Revoked | CredentialLifecycle::Destroyed)
            )
        {
            return Err(CredentialHistoryEvolveError::InvalidTransition);
        }
        current.provider_revoke_outcome = Some(outcome.into());
        Ok(self.clone())
    }

    fn apply_material_destroyed(
        &mut self,
        event: &CredentialMaterialDestroyed,
    ) -> Result<Self, CredentialHistoryEvolveError> {
        let secret_ref = require_secret_ref(event.secret_ref.as_option())?;
        let parent = require_resource_parent(event.resource_parent.as_option())?;
        let scope = event
            .scope
            .as_known()
            .ok_or_else(|| invalid("material destroy scope is unspecified"))?;
        let current = self.present_mut().ok_or(CredentialHistoryEvolveError::MissingGenesis)?;
        require_scope(current, secret_ref, parent)?;
        match scope {
            trogonai_secrets_credentials_proto::v1alpha1::MaterialDestroyScope::SupersededVersions => {
                if current.lifecycle.as_known() != Some(CredentialLifecycle::Active) {
                    return Err(CredentialHistoryEvolveError::InvalidTransition);
                }
            }
            trogonai_secrets_credentials_proto::v1alpha1::MaterialDestroyScope::AllVersions => {
                if !matches!(
                    current.lifecycle.as_known(),
                    Some(CredentialLifecycle::Retired | CredentialLifecycle::Revoked | CredentialLifecycle::Destroyed)
                ) {
                    return Err(CredentialHistoryEvolveError::InvalidTransition);
                }
                current.lifecycle = CredentialLifecycle::Destroyed.into();
                current
                    .open_cleanup_debt
                    .retain(|kind| kind.as_known() != Some(CleanupObligationKind::MaterialUndestroyed));
            }
            trogonai_secrets_credentials_proto::v1alpha1::MaterialDestroyScope::Unspecified => {
                return Err(invalid("material destroy scope is unspecified"));
            }
        }
        Ok(self.clone())
    }

    fn apply_cleanup_debt_recorded(
        &mut self,
        event: &CredentialCleanupDebtRecorded,
    ) -> Result<Self, CredentialHistoryEvolveError> {
        let secret_ref = require_secret_ref(event.secret_ref.as_option())?;
        let parent = require_resource_parent(event.resource_parent.as_option())?;
        let kind = event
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
        let current = self.present_mut().ok_or(CredentialHistoryEvolveError::MissingGenesis)?;
        require_scope(current, secret_ref, parent)?;
        if current.lifecycle.as_known() == Some(CredentialLifecycle::Destroyed) {
            return Err(CredentialHistoryEvolveError::InvalidTransition);
        }
        if !current
            .open_cleanup_debt
            .iter()
            .any(|existing| existing.as_known() == Some(kind))
        {
            current.open_cleanup_debt.push(kind.into());
        }
        Ok(self.clone())
    }

    fn apply_resealed(&mut self, event: &CredentialResealed) -> Result<Self, CredentialHistoryEvolveError> {
        let secret_ref = require_secret_ref(event.secret_ref.as_option())?;
        let parent = require_resource_parent(event.resource_parent.as_option())?;
        if event.bundle_generation == 0 {
            return Err(invalid("bundle_generation is zero"));
        }
        let version = event.secret_version_ref.as_option().ok_or_else(missing_field)?;
        if version.secret.as_option() != Some(secret_ref) || version.version == 0 {
            return Err(CredentialHistoryEvolveError::ScopeMismatch);
        }
        let current = self.present_mut().ok_or(CredentialHistoryEvolveError::MissingGenesis)?;
        require_scope(current, secret_ref, parent)?;
        if current.kind.as_known() != Some(CredentialKind::OauthTokenSet)
            || !matches!(
                current.lifecycle.as_known(),
                Some(CredentialLifecycle::Active | CredentialLifecycle::Unusable)
            )
            || current.unsettled_refresh.is_set()
            || current.bundle_generation != Some(event.bundle_generation)
        {
            return Err(CredentialHistoryEvolveError::InvalidTransition);
        }
        current.current_version = event.secret_version_ref.clone();
        Ok(self.clone())
    }
}

/// Returns whether `candidate` is a subset of `current` authority.
pub fn authority_is_narrower(candidate: &GrantedAuthority, current: &GrantedAuthority) -> bool {
    authority_is_subset(candidate, current)
}

/// Returns whether `secret_ref` is a valid opaque 43 character identifier.
pub fn is_valid_secret_ref(secret_ref: &SecretRef) -> bool {
    valid_secret_ref(secret_ref)
}

/// Returns whether `parent` is a valid project or platform container.
pub fn is_valid_resource_parent(parent: &CredentialResourceParent) -> bool {
    valid_resource_parent(parent)
}
