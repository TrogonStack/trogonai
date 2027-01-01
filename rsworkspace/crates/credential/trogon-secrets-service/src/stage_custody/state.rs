use buffa_types::google::protobuf::Timestamp;
use trogon_decider::{Evolve, Terminal, TerminalCheck};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuthorizationAttemptRef, CleanupObligationKind, ConnectionId, CredentialResourceParent, ProjectResourceParent,
    StageDiscardEvidence, StageDiscardTerminalOutcome, StagePromotionBinding, StagePromotionProtection,
    credential_resource_parent,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::{
    CredentialBundleStaged, CredentialCleanupDebtRecorded, CredentialMaterialDestroyed, CredentialStageDiscarded,
    CredentialStagePromoted, CredentialStagePromotionProtected, StageDiscardReason, TokenBundle, credential_event,
};

use super::error::StageCommandError;
use crate::broker_credential_history::{CredentialHistoryEvent, is_valid_resource_parent, is_valid_secret_ref};

/// The staged lifecycle, independent of the live token-set lifecycle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StagedLifecycle {
    Staged,
    Retired,
    Destroyed,
}

/// The terminal discard recorded on a staged stream.
#[derive(Clone, Debug, PartialEq)]
pub struct StageDiscard {
    pub reason: StageDiscardReason,
    pub evidence: StageDiscardEvidence,
}

/// The folded state of one staged token-set stream.
#[derive(Clone, Debug, PartialEq)]
pub struct StagedCredential {
    pub secret_ref: SecretRef,
    pub attempt_ref: AuthorizationAttemptRef,
    pub connection_id: ConnectionId,
    pub bundle: TokenBundle,
    pub expires_at: Timestamp,
    pub resource_parent: CredentialResourceParent,
    pub protection: Option<StagePromotionProtection>,
    pub lifecycle: StagedLifecycle,
    pub promoted_to: Option<SecretRef>,
    pub discard: Option<StageDiscard>,
    pub cleanup_debt: Vec<CleanupObligationKind>,
}

impl StagedCredential {
    /// The staged version, which is version 1 at the staging path.
    pub fn current_version(&self) -> SecretVersionRef {
        self.bundle.secret_version_ref.as_option().cloned().unwrap_or_default()
    }
}

/// An empty stream is the initial state. Only evolution can introduce a stage,
/// after checking the bundle and its custody scope.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StagedCredentialState(Option<StagedCredential>);

impl StagedCredentialState {
    pub fn present(&self) -> Option<&StagedCredential> {
        self.0.as_ref()
    }
}

fn invalid(message: impl Into<String>) -> StageCommandError {
    StageCommandError::Invalid(message.into())
}

fn require_secret_ref(secret_ref: Option<&SecretRef>) -> Result<&SecretRef, StageCommandError> {
    let secret_ref = secret_ref.ok_or_else(|| invalid("secret_ref is required"))?;
    if !is_valid_secret_ref(secret_ref) {
        return Err(invalid("secret_ref is not a 43 character base64url identifier"));
    }
    Ok(secret_ref)
}

fn require_project_parent(
    parent: Option<&CredentialResourceParent>,
) -> Result<&ProjectResourceParent, StageCommandError> {
    let parent = parent.ok_or_else(|| invalid("resource_parent is required"))?;
    if !is_valid_resource_parent(parent) {
        return Err(invalid("resource_parent is invalid"));
    }
    match parent.scope.as_ref() {
        Some(credential_resource_parent::Scope::Project(project)) => Ok(project),
        _ => Err(invalid("a staged bundle requires a project resource parent")),
    }
}

fn require_attempt_ref(
    attempt_ref: Option<&AuthorizationAttemptRef>,
) -> Result<&AuthorizationAttemptRef, StageCommandError> {
    let attempt_ref = attempt_ref.ok_or_else(|| invalid("attempt_ref is required"))?;
    if attempt_ref
        .attempt_id
        .as_option()
        .is_none_or(|attempt| attempt.value.is_empty())
    {
        return Err(invalid("attempt_id is empty"));
    }
    if attempt_ref.resource_parent.as_option().is_none() {
        return Err(invalid("attempt resource_parent is required"));
    }
    Ok(attempt_ref)
}

fn require_bundle<'a>(
    bundle: Option<&'a TokenBundle>,
    secret_ref: &SecretRef,
) -> Result<&'a TokenBundle, StageCommandError> {
    let bundle = bundle.ok_or_else(|| invalid("bundle is required"))?;
    let version = bundle
        .secret_version_ref
        .as_option()
        .ok_or_else(|| invalid("bundle secret_version_ref is required"))?;
    if version.secret.as_option() != Some(secret_ref) || version.version == 0 {
        return Err(StageCommandError::ScopeMismatch);
    }
    let authority = bundle
        .granted_authority
        .as_option()
        .ok_or_else(|| invalid("bundle granted_authority is required"))?;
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

fn require_expiry(expires_at: Option<&Timestamp>) -> Result<&Timestamp, StageCommandError> {
    let expires_at = expires_at.ok_or_else(|| invalid("expires_at is required"))?;
    if expires_at.seconds <= 0 || !(0..1_000_000_000).contains(&expires_at.nanos) {
        return Err(invalid("expires_at is invalid"));
    }
    Ok(expires_at)
}

fn require_connection_id(connection_id: Option<&ConnectionId>) -> Result<&ConnectionId, StageCommandError> {
    let connection_id = connection_id.ok_or_else(|| invalid("connection_id is required"))?;
    if connection_id.value.is_empty() {
        return Err(invalid("connection_id is empty"));
    }
    Ok(connection_id)
}

pub(super) fn require_genesis(event: &CredentialBundleStaged) -> Result<(), StageCommandError> {
    let secret_ref = require_secret_ref(event.secret_ref.as_option())?;
    let attempt_ref = require_attempt_ref(event.attempt_ref.as_option())?;
    let project = require_project_parent(event.resource_parent.as_option())?;
    if attempt_ref.resource_parent.as_option() != Some(project) {
        return Err(StageCommandError::ScopeMismatch);
    }
    require_connection_id(event.connection_id.as_option())?;
    let bundle = require_bundle(event.bundle.as_option(), secret_ref)?;
    if bundle.secret_version_ref.version != 1 {
        return Err(invalid("a staged bundle starts at version 1"));
    }
    require_expiry(event.expires_at.as_option())?;
    Ok(())
}

pub(super) fn require_binding(
    binding: &StagePromotionBinding,
    secret_ref: &SecretRef,
    parent: &CredentialResourceParent,
) -> Result<(), StageCommandError> {
    let attempt_ref = require_attempt_ref(binding.attempt_ref.as_option())?;
    let staged_ref = binding
        .staged_bundle_ref
        .as_option()
        .ok_or_else(|| invalid("binding staged_bundle_ref is required"))?;
    require_connection_id(binding.connection_id.as_option())?;
    if attempt_ref.resource_parent.as_option() != Some(require_project_parent(Some(parent))?)
        || staged_ref.secret.as_option() != Some(secret_ref)
        || staged_ref.version == 0
        || binding.authorization_generation == 0
    {
        return Err(StageCommandError::ScopeMismatch);
    }
    Ok(())
}

pub(super) fn require_promotion(
    promoted_to: &SecretRef,
    protection: &StagePromotionProtection,
    secret_ref: &SecretRef,
    parent: &CredentialResourceParent,
) -> Result<(), StageCommandError> {
    if protection.stage_stream_revision == 0 {
        return Err(invalid("stage_stream_revision is zero"));
    }
    let binding = protection
        .binding
        .as_option()
        .ok_or_else(|| invalid("promotion binding is required"))?;
    require_binding(binding, secret_ref, parent)?;
    require_secret_ref(Some(promoted_to))?;
    if promoted_to == secret_ref {
        return Err(invalid("promoted_to must differ from the staged SecretRef"));
    }
    Ok(())
}

pub(super) fn require_discard(
    reason: StageDiscardReason,
    evidence: &StageDiscardEvidence,
    parent: &CredentialResourceParent,
) -> Result<(), StageCommandError> {
    let attempt_ref = require_attempt_ref(evidence.attempt_ref.as_option())?;
    if attempt_ref.resource_parent.as_option() != Some(require_project_parent(Some(parent))?)
        || evidence.terminal_attempt_revision == 0
        || evidence.terminal_outcome.as_known().is_none()
        || !discard_reason_matches(reason, evidence)
    {
        return Err(StageCommandError::ScopeMismatch);
    }
    Ok(())
}

fn discard_reason_matches(reason: StageDiscardReason, evidence: &StageDiscardEvidence) -> bool {
    let outcome = evidence.terminal_outcome.as_known();
    match reason {
        StageDiscardReason::OrphanSweep => true,
        StageDiscardReason::AttemptAborted => outcome == Some(StageDiscardTerminalOutcome::Cancelled),
        StageDiscardReason::AttemptFailed | StageDiscardReason::AttemptLost => {
            outcome == Some(StageDiscardTerminalOutcome::Failed)
        }
        StageDiscardReason::AttemptExpired => outcome == Some(StageDiscardTerminalOutcome::Expired),
        StageDiscardReason::Unspecified => false,
    }
}

/// How the staged credential ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StagedCredentialTerminalReason {
    /// The staged credential material was destroyed.
    Destroyed,
}

impl Terminal for StagedCredentialState {
    type Reason = StagedCredentialTerminalReason;

    fn terminal_reason(state: TerminalCheck<Self>) -> Option<Self::Reason> {
        (state.present()?.lifecycle == StagedLifecycle::Destroyed).then_some(StagedCredentialTerminalReason::Destroyed)
    }
}

impl Evolve<CredentialHistoryEvent> for StagedCredentialState {
    type Error = StageCommandError;

    fn evolve(self, event: &CredentialHistoryEvent) -> Result<Self, Self::Error> {
        let payload = event
            .as_proto()
            .event
            .as_ref()
            .ok_or_else(|| invalid("credential event is missing its payload"))?;
        match payload {
            credential_event::Event::BundleStaged(event) => self.apply_bundle_staged(event),
            credential_event::Event::StagePromotionProtected(event) => self.apply_promotion_protected(event),
            credential_event::Event::StagePromoted(event) => self.apply_stage_promoted(event),
            credential_event::Event::StageDiscarded(event) => self.apply_stage_discarded(event),
            credential_event::Event::MaterialDestroyed(event) => self.apply_material_destroyed(event),
            credential_event::Event::CleanupDebtRecorded(event) => self.apply_cleanup_debt(event),
            _ => Err(StageCommandError::Invalid(
                "event is outside staged credential history".to_owned(),
            )),
        }
    }
}

impl StagedCredential {
    pub(super) fn require_scope(
        &self,
        secret: Option<&SecretRef>,
        parent: Option<&CredentialResourceParent>,
    ) -> Result<(), StageCommandError> {
        if secret != Some(&self.secret_ref) || parent != Some(&self.resource_parent) {
            return Err(StageCommandError::ScopeMismatch);
        }
        Ok(())
    }

    pub(super) fn require_protectable(&self, binding: &StagePromotionBinding) -> Result<(), StageCommandError> {
        if self.lifecycle != StagedLifecycle::Staged {
            return Err(StageCommandError::NotStaged);
        }
        if self.protection.is_some() {
            return Err(StageCommandError::AlreadyApplied);
        }
        if binding.attempt_ref.as_option() != Some(&self.attempt_ref)
            || binding.connection_id.as_option() != Some(&self.connection_id)
            || binding.staged_bundle_ref != self.bundle.secret_version_ref
        {
            return Err(StageCommandError::ScopeMismatch);
        }
        Ok(())
    }

    pub(super) fn require_promotable(&self, protection: &StagePromotionProtection) -> Result<(), StageCommandError> {
        if self.lifecycle != StagedLifecycle::Staged {
            return Err(StageCommandError::AlreadyApplied);
        }
        if self
            .protection
            .as_ref()
            .and_then(|existing| existing.binding.as_option())
            != protection.binding.as_option()
        {
            return Err(StageCommandError::ScopeMismatch);
        }
        Ok(())
    }

    pub(super) fn require_discardable(&self, evidence: &StageDiscardEvidence) -> Result<(), StageCommandError> {
        if self.lifecycle != StagedLifecycle::Staged {
            return Err(StageCommandError::AlreadyApplied);
        }
        if self.protection.is_some() {
            return Err(StageCommandError::Protected);
        }
        if evidence.attempt_ref.as_option() != Some(&self.attempt_ref) {
            return Err(StageCommandError::ScopeMismatch);
        }
        Ok(())
    }

    pub(super) fn require_retired(&self) -> Result<(), StageCommandError> {
        if self.lifecycle != StagedLifecycle::Retired {
            return Err(StageCommandError::NotStaged);
        }
        Ok(())
    }
}

impl StagedCredentialState {
    fn apply_bundle_staged(mut self, event: &CredentialBundleStaged) -> Result<Self, StageCommandError> {
        if self.0.is_some() {
            return Err(StageCommandError::AlreadyExists);
        }
        require_genesis(event)?;
        self.0 = Some(StagedCredential {
            secret_ref: (*event.secret_ref).clone(),
            attempt_ref: (*event.attempt_ref).clone(),
            connection_id: (*event.connection_id).clone(),
            bundle: (*event.bundle).clone(),
            expires_at: (*event.expires_at).clone(),
            resource_parent: (*event.resource_parent).clone(),
            protection: None,
            lifecycle: StagedLifecycle::Staged,
            promoted_to: None,
            discard: None,
            cleanup_debt: Vec::new(),
        });
        Ok(self)
    }

    fn apply_promotion_protected(
        mut self,
        event: &CredentialStagePromotionProtected,
    ) -> Result<Self, StageCommandError> {
        let staged = self.0.as_mut().ok_or(StageCommandError::Missing)?;
        staged.require_scope(event.secret_ref.as_option(), event.resource_parent.as_option())?;
        let binding = event
            .binding
            .as_option()
            .ok_or_else(|| invalid("promotion binding is required"))?;
        require_binding(binding, &staged.secret_ref, &staged.resource_parent)?;
        staged.require_protectable(binding)?;
        staged.protection = Some(StagePromotionProtection {
            binding: event.binding.clone(),
            stage_stream_revision: 0,
        });
        Ok(self)
    }

    fn apply_stage_promoted(mut self, event: &CredentialStagePromoted) -> Result<Self, StageCommandError> {
        let staged = self.0.as_mut().ok_or(StageCommandError::Missing)?;
        staged.require_scope(event.secret_ref.as_option(), event.resource_parent.as_option())?;
        let protection = event
            .promotion_protection
            .as_option()
            .ok_or_else(|| invalid("promotion protection is required"))?;
        let promoted_to = event
            .promoted_to
            .as_option()
            .ok_or_else(|| invalid("secret_ref is required"))?;
        require_promotion(promoted_to, protection, &staged.secret_ref, &staged.resource_parent)?;
        staged.require_promotable(protection)?;
        staged.protection = Some(protection.clone());
        staged.promoted_to = Some(promoted_to.clone());
        staged.lifecycle = StagedLifecycle::Retired;
        Ok(self)
    }

    fn apply_stage_discarded(mut self, event: &CredentialStageDiscarded) -> Result<Self, StageCommandError> {
        let staged = self.0.as_mut().ok_or(StageCommandError::Missing)?;
        staged.require_scope(event.secret_ref.as_option(), event.resource_parent.as_option())?;
        let reason = event
            .reason
            .as_known()
            .ok_or_else(|| invalid("discard reason is unspecified"))?;
        let evidence = event
            .discard_evidence
            .as_option()
            .ok_or_else(|| invalid("discard evidence is required"))?;
        require_discard(reason, evidence, &staged.resource_parent)?;
        staged.require_discardable(evidence)?;
        staged.discard = Some(StageDiscard {
            reason,
            evidence: evidence.clone(),
        });
        staged.lifecycle = StagedLifecycle::Retired;
        Ok(self)
    }

    fn apply_material_destroyed(mut self, event: &CredentialMaterialDestroyed) -> Result<Self, StageCommandError> {
        let staged = self.0.as_mut().ok_or(StageCommandError::Missing)?;
        staged.require_scope(event.secret_ref.as_option(), event.resource_parent.as_option())?;
        if staged.lifecycle == StagedLifecycle::Destroyed {
            return Ok(self);
        }
        staged.require_retired()?;
        if event.scope.as_known()
            != Some(trogonai_secrets_credentials_proto::v1alpha1::MaterialDestroyScope::AllVersions)
        {
            return Err(StageCommandError::NotStaged);
        }
        staged.lifecycle = StagedLifecycle::Destroyed;
        staged
            .cleanup_debt
            .retain(|kind| kind != &CleanupObligationKind::MaterialUndestroyed);
        Ok(self)
    }

    fn apply_cleanup_debt(mut self, event: &CredentialCleanupDebtRecorded) -> Result<Self, StageCommandError> {
        let staged = self.0.as_mut().ok_or(StageCommandError::Missing)?;
        staged.require_scope(event.secret_ref.as_option(), event.resource_parent.as_option())?;
        if staged.lifecycle == StagedLifecycle::Destroyed {
            return Ok(self);
        }
        let kind = event
            .kind
            .as_known()
            .ok_or_else(|| invalid("cleanup obligation kind is unspecified"))?;
        if !staged.cleanup_debt.contains(&kind) {
            staged.cleanup_debt.push(kind);
        }
        Ok(self)
    }
}
