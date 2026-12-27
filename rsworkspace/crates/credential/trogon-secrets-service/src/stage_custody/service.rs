use buffa::MessageField;
use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogonai_proto::connections::types::v1alpha1::{
    AuthorizationAttemptId, AuthorizationAttemptRef, CleanupObligationKind, ConnectionId, ProjectResourceParent,
    StageDiscardEvidence, StageDiscardTerminalOutcome, StagePromotionBinding, StagePromotionProtection,
    credential_resource_parent,
};
use trogonai_proto::secrets::credentials::v1alpha1::{
    CredentialKind, CredentialLifecycle, CredentialPurpose, PromoteTokenBundle, ProtectStagePromotion,
    StageDiscardReason, StageTokenBundle, TokenBundle,
};
use trogonai_proto::secrets::v1alpha1::{SecretRef, SecretVersionRef};

use super::commands::{
    CloseStageCommand, CloseStageOutcome, DestroyStageMaterialCommand, RecordStageCleanupDebtCommand,
};
use super::error::{StageError, StageStoreError};
use super::ports::{
    AttemptStageFacts, CommittedActivation, StageAuthority, StageCaller, StageClaimState, StageMaterial,
    StageMaterialPromotion, StageTarget,
};
use super::state::{StagedCredential, StagedLifecycle};
use super::store::{
    CLEANUP_COMMAND_NAMESPACE, CLOSE_COMMAND_NAMESPACE, DESTROY_COMMAND_NAMESPACE, PROMOTE_COMMAND_NAMESPACE,
    PROTECT_COMMAND_NAMESPACE, STAGE_COMMAND_NAMESPACE, StageStore, command_id,
};
use super::{live_secret_ref_for_connection, staged_secret_ref_for_attempt};
use crate::broker_credential_history::credential_history_stream_id;

/// The acknowledged staged genesis.
#[derive(Clone, Debug, PartialEq)]
pub struct StageReceipt {
    pub staged_bundle_ref: SecretVersionRef,
    pub stage_stream_revision: u64,
}

/// Authorized staged metadata plus the custody-issued live target.
#[derive(Clone, Debug, PartialEq)]
pub struct StagedBundleMetadata {
    pub recorded_at: std::time::SystemTime,
    pub attempt_ref: AuthorizationAttemptRef,
    pub staged_bundle_ref: SecretVersionRef,
    pub bundle: TokenBundle,
    pub live_secret_ref: SecretRef,
    pub live_bundle_generation: u64,
}

/// The acknowledged live promotion, also returned on exact retries.
#[derive(Clone, Debug, PartialEq)]
pub struct PromotionAck {
    pub protection: StagePromotionProtection,
    pub live_bundle_ref: SecretVersionRef,
    pub live_bundle_generation: u64,
    pub live_stream_revision: u64,
}

/// The acknowledged stage closure.
#[derive(Clone, Debug, PartialEq)]
pub struct StageClosureAck {
    pub attempt_ref: AuthorizationAttemptRef,
    pub staged_bundle_ref: SecretVersionRef,
    pub stage_stream_revision: u64,
}

/// Custody-side staged bundle operations.
pub struct StageCustodyService<S, A, M> {
    store: StageStore<S>,
    authority: A,
    material: M,
}

impl<S, A, M> StageCustodyService<S, A, M>
where
    S: StreamRead<str> + StreamAppend<str>,
    A: StageAuthority,
    M: StageMaterial,
{
    pub fn new(store: StageStore<S>, authority: A, material: M) -> Self {
        Self {
            store,
            authority,
            material,
        }
    }

    /// The staged/live stream store used by this service.
    pub fn store(&self) -> &StageStore<S> {
        &self.store
    }

    /// Records the staged genesis. Repeated identical staging is idempotent.
    pub async fn stage_token_bundle(&self, command: StageTokenBundle) -> Result<StageReceipt, StageError> {
        let attempt_ref = command
            .attempt_ref
            .as_option()
            .cloned()
            .ok_or_else(|| StageError::Invalid("attempt_ref is required".to_owned()))?;
        let attempt_id = attempt_ref
            .attempt_id
            .as_option()
            .cloned()
            .ok_or_else(|| StageError::Invalid("attempt_id is required".to_owned()))?;
        let secret_ref = command
            .secret_ref
            .as_option()
            .cloned()
            .ok_or_else(|| StageError::Invalid("secret_ref is required".to_owned()))?;
        if secret_ref != staged_secret_ref_for_attempt(&attempt_id) {
            return Err(StageError::Invalid(
                "staged SecretRef is not derived from the attempt".to_owned(),
            ));
        }
        let expected_parent = self.project_parent()?;
        if attempt_ref.resource_parent.as_option() != Some(expected_parent)
            || command.resource_parent.as_option() != Some(self.store.resource_parent())
        {
            return Err(StageError::Invalid("staged custody parent does not match".to_owned()));
        }
        let command_id = command_id(
            STAGE_COMMAND_NAMESPACE,
            &[b"stage", attempt_id.value.as_bytes(), secret_ref.id.as_bytes()],
        )?;
        let existing = self.store.load_by_secret_ref(&secret_ref).await?;
        if let Some(staged) = existing.present() {
            if staged.attempt_ref == attempt_ref
                && staged.bundle == command.bundle.as_option().cloned().unwrap_or_default()
                && staged.expires_at == command.expires_at.as_option().cloned().unwrap_or_default()
                && staged.connection_id == command.connection_id.as_option().cloned().unwrap_or_default()
            {
                return Ok(StageReceipt {
                    staged_bundle_ref: staged.current_version(),
                    stage_stream_revision: existing.revision_u64().unwrap_or_default(),
                });
            }
            return Err(StageError::Refused(
                "a different staged bundle already exists for this attempt".to_owned(),
            ));
        }
        let revision = self.store.stage_token_bundle(command, command_id).await?;
        Ok(StageReceipt {
            staged_bundle_ref: SecretVersionRef {
                secret: MessageField::some(secret_ref),
                version: 1,
            },
            stage_stream_revision: revision,
        })
    }

    /// Reads authorized staged metadata, or authorized absence.
    pub async fn staged(
        &self,
        caller: &StageCaller,
        attempt_ref: &AuthorizationAttemptRef,
        exact: Option<&SecretVersionRef>,
    ) -> Result<Option<StagedBundleMetadata>, StageError> {
        let facts = self.authority.admit(caller, attempt_ref).await?;
        self.ensure_attempt_scope(attempt_ref)?;
        let attempt_id = attempt_ref
            .attempt_id
            .as_option()
            .ok_or_else(|| StageError::Invalid("attempt_id is required".to_owned()))?;
        let staged_ref = staged_secret_ref_for_attempt(attempt_id);
        if let Some(exact) = exact
            && (exact.secret.as_option() != Some(&staged_ref) || exact.version != 1)
        {
            return Err(StageError::NotFound);
        }
        let snapshot = self.store.load_by_secret_ref(&staged_ref).await?;
        let Some(staged) = snapshot.present() else {
            return Ok(None);
        };
        if &staged.attempt_ref != attempt_ref {
            return Err(StageError::Denied);
        }
        if staged.connection_id != *facts.target.connection_id() {
            return Err(StageError::Refused(
                "staged bundle belongs to another connection".to_owned(),
            ));
        }
        let (live_secret_ref, live_bundle_generation) = self.live_target(&facts.target).await?;
        let genesis = snapshot.events.first().ok_or(StageError::NotFound)?;
        Ok(Some(StagedBundleMetadata {
            recorded_at: genesis.recorded_at.into(),
            attempt_ref: staged.attempt_ref.clone(),
            staged_bundle_ref: staged.current_version(),
            bundle: staged.bundle.clone(),
            live_secret_ref,
            live_bundle_generation,
        }))
    }

    /// Appends the immutable promotion binding and returns its receipt.
    pub async fn protect(
        &self,
        caller: &StageCaller,
        binding: StagePromotionBinding,
    ) -> Result<StagePromotionProtection, StageError> {
        let attempt_ref = binding
            .attempt_ref
            .as_option()
            .cloned()
            .ok_or_else(|| StageError::Invalid("binding attempt_ref is required".to_owned()))?;
        let staged_bundle_ref = binding
            .staged_bundle_ref
            .as_option()
            .cloned()
            .ok_or_else(|| StageError::Invalid("binding staged_bundle_ref is required".to_owned()))?;
        let connection_id = binding
            .connection_id
            .as_option()
            .cloned()
            .ok_or_else(|| StageError::Invalid("binding connection_id is required".to_owned()))?;
        if binding.authorization_generation == 0 || staged_bundle_ref.version == 0 {
            return Err(StageError::Invalid(
                "binding generation and version are required".to_owned(),
            ));
        }
        let facts = self.authority.admit(caller, &attempt_ref).await?;
        self.ensure_attempt_scope(&attempt_ref)?;
        let attempt_id = attempt_ref
            .attempt_id
            .as_option()
            .ok_or_else(|| StageError::Invalid("attempt_id is required".to_owned()))?;
        let staged_ref = staged_secret_ref_for_attempt(attempt_id);
        if staged_bundle_ref.secret.as_option() != Some(&staged_ref)
            || staged_bundle_ref.version != 1
            || connection_id != *facts.target.connection_id()
            || binding.authorization_generation != facts.target.authorization_generation()
        {
            return Err(StageError::Refused(
                "protection does not match the attempt and custody target".to_owned(),
            ));
        }
        match (&facts.target, facts.claim) {
            (StageTarget::Fresh { .. }, StageClaimState::Held)
            | (StageTarget::Reconnect { .. }, StageClaimState::Bound) => {}
            _ => {
                return Err(StageError::Refused(
                    "the provider-account claim is not held or bound for this target".to_owned(),
                ));
            }
        }
        let snapshot = self.store.load_by_secret_ref(&staged_ref).await?;
        let staged = snapshot.present().ok_or(StageError::NotFound)?;
        if staged.attempt_ref != attempt_ref || staged.connection_id != connection_id {
            return Err(StageError::Denied);
        }
        if let Some(existing) = staged.protection.as_ref() {
            if existing.binding.as_option() == Some(&binding) {
                return Ok(StagePromotionProtection {
                    binding: binding.into(),
                    stage_stream_revision: snapshot.protection_revision.unwrap_or_default(),
                });
            }
            return Err(StageError::Refused(
                "the staged bundle already carries a different protection".to_owned(),
            ));
        }
        if staged.lifecycle != StagedLifecycle::Staged {
            return Err(StageError::Refused("the staged bundle is closed".to_owned()));
        }
        let command = ProtectStagePromotion {
            secret_ref: MessageField::some(staged_ref.clone()),
            binding: MessageField::some(binding.clone()),
            resource_parent: MessageField::some(staged.resource_parent.clone()),
        };
        let command_id = command_id(
            PROTECT_COMMAND_NAMESPACE,
            &[
                b"protect",
                staged_ref.id.as_bytes(),
                attempt_id.value.as_bytes(),
                connection_id.value.as_bytes(),
                &binding.authorization_generation.to_be_bytes(),
            ],
        )?;
        match self.store.protect(command, command_id, snapshot.revision).await {
            Ok(revision) => Ok(StagePromotionProtection {
                binding: binding.into(),
                stage_stream_revision: revision,
            }),
            Err(StageStoreError::Conflict) => Err(StageError::Conflict),
            Err(error) => Err(error.into()),
        }
    }

    /// Promotes the protected staged bundle into the connection's live token set.
    pub async fn promote(
        &self,
        caller: &StageCaller,
        protection: StagePromotionProtection,
    ) -> Result<PromotionAck, StageError> {
        let binding = protection
            .binding
            .as_option()
            .cloned()
            .ok_or_else(|| StageError::Invalid("protection binding is required".to_owned()))?;
        if protection.stage_stream_revision == 0 || binding.authorization_generation == 0 {
            return Err(StageError::Invalid(
                "protection revision and generation are required".to_owned(),
            ));
        }
        let attempt_ref = binding
            .attempt_ref
            .as_option()
            .cloned()
            .ok_or_else(|| StageError::Invalid("protection attempt_ref is required".to_owned()))?;
        let staged_ref = binding
            .staged_bundle_ref
            .as_option()
            .cloned()
            .ok_or_else(|| StageError::Invalid("protection staged_bundle_ref is required".to_owned()))?;
        let connection_id = binding
            .connection_id
            .as_option()
            .cloned()
            .ok_or_else(|| StageError::Invalid("protection connection_id is required".to_owned()))?;
        let attempt_id = attempt_ref
            .attempt_id
            .as_option()
            .cloned()
            .ok_or_else(|| StageError::Invalid("attempt_id is required".to_owned()))?;
        if staged_ref.secret.as_option() != Some(&staged_secret_ref_for_attempt(&attempt_id)) || staged_ref.version != 1
        {
            return Err(StageError::Invalid(
                "protection does not name the attempt's stage".to_owned(),
            ));
        }
        let facts = self.authority.admit(caller, &attempt_ref).await?;
        self.ensure_attempt_scope(&attempt_ref)?;
        let staged_secret_ref = staged_ref.secret.as_option().cloned().unwrap_or_default();
        let snapshot = self.store.load_by_secret_ref(&staged_secret_ref).await?;
        let staged = snapshot.present().ok_or(StageError::NotFound)?;
        if staged
            .protection
            .as_ref()
            .and_then(|existing| existing.binding.as_option())
            != protection.binding.as_option()
            || snapshot.protection_revision != Some(protection.stage_stream_revision)
        {
            return Err(StageError::Refused(
                "the protection receipt is not the staged stream's protection".to_owned(),
            ));
        }
        let target_live_ref = self.target_live_ref(&facts.target)?;
        if let Some(existing) = self.store.find_live_promotion(&target_live_ref, &protection).await? {
            self.ensure_promoted_closure(staged, &protection, &existing.secret_ref, snapshot.revision)
                .await?;
            return Ok(PromotionAck {
                protection,
                live_bundle_ref: existing
                    .bundle
                    .secret_version_ref
                    .as_option()
                    .cloned()
                    .unwrap_or_default(),
                live_bundle_generation: existing.bundle_generation,
                live_stream_revision: existing.stream_position,
            });
        }
        if connection_id != *facts.target.connection_id()
            || binding.authorization_generation != facts.target.authorization_generation()
            || facts.captured_staged_ref.as_ref() != Some(&staged_ref)
            || facts.claim != StageClaimState::Bound
        {
            return Err(StageError::Refused(
                "promotion does not match the captured attempt and bound claim".to_owned(),
            ));
        }
        let activation = self
            .authority
            .activation(&protection)
            .await?
            .ok_or_else(|| StageError::Refused("the connection activation is not committed".to_owned()))?;
        self.verify_activation(&activation, &facts, &attempt_id, &connection_id, &protection)?;
        let live_secret_ref = activation.live_secret_ref.clone();
        if live_secret_ref != target_live_ref {
            return Err(StageError::Refused(
                "the activation names a different live token set".to_owned(),
            ));
        }
        let live_snapshot = self
            .store
            .history()
            .load(&live_secret_ref)
            .await
            .map_err(|error| StageError::Unavailable(error.to_string()))?;
        let (live_bundle_generation, expected_live_version) = match &facts.target {
            StageTarget::Fresh { .. } => {
                if live_snapshot.revision.is_some() || live_snapshot.present().is_some() {
                    return Err(StageError::Refused(
                        "the custody-issued live token set already exists".to_owned(),
                    ));
                }
                (1, None)
            }
            StageTarget::Reconnect { .. } => {
                if live_snapshot.revision.is_none() {
                    return Err(StageError::Refused("the live token set does not exist".to_owned()));
                }
                let current = live_snapshot
                    .present()
                    .ok_or_else(|| StageError::Refused("the live token set does not exist".to_owned()))?;
                if current.kind.as_known() != Some(CredentialKind::OauthTokenSet)
                    || current.purpose.as_known() != Some(CredentialPurpose::Live)
                    || !matches!(
                        current.lifecycle.as_known(),
                        Some(CredentialLifecycle::Active | CredentialLifecycle::Unusable)
                    )
                {
                    return Err(StageError::Refused(
                        "the live credential is not an OAuth token set".to_owned(),
                    ));
                }
                if current.unsettled_refresh.is_set() {
                    return Err(StageError::Refused(
                        "the live token set has an unsettled refresh".to_owned(),
                    ));
                }
                let version = current
                    .current_version
                    .as_option()
                    .filter(|version| version.secret.as_option() == Some(&live_secret_ref) && version.version != 0)
                    .ok_or(StageError::Integrity)?;
                let generation = current
                    .bundle_generation
                    .unwrap_or_default()
                    .checked_add(1)
                    .ok_or_else(|| StageError::Invalid("live bundle generation is exhausted".to_owned()))?;
                (generation, Some(version.clone()))
            }
        };
        let written_version = match &expected_live_version {
            Some(predecessor) => predecessor.version.checked_add(1).ok_or(StageError::Integrity)?,
            None => 1,
        };
        let promoted = self
            .material
            .promote(StageMaterialPromotion {
                staged_bundle_ref: staged_ref.clone(),
                live_secret_ref: live_secret_ref.clone(),
                expected_live_version,
                live_bundle_generation,
                bundle: staged.bundle.clone(),
            })
            .await?;
        if promoted.live_bundle_ref.secret.as_option() != Some(&live_secret_ref)
            || promoted.live_bundle_ref.version != written_version
        {
            return Err(StageError::Integrity);
        }
        let mut live_bundle = staged.bundle.clone();
        live_bundle.secret_version_ref = MessageField::some(promoted.live_bundle_ref.clone());
        let command = PromoteTokenBundle {
            secret_ref: MessageField::some(live_secret_ref.clone()),
            connection_id: MessageField::some(connection_id.clone()),
            attempt_ref: MessageField::some(attempt_ref.clone()),
            staged_secret_ref: MessageField::some(staged_secret_ref.clone()),
            bundle_generation: live_bundle_generation,
            bundle: MessageField::some(live_bundle),
            resource_parent: MessageField::some(staged.resource_parent.clone()),
            promotion_protection: MessageField::some(protection.clone()),
        };
        let command_id = command_id(
            PROMOTE_COMMAND_NAMESPACE,
            &[
                b"promote",
                staged_ref
                    .secret
                    .as_option()
                    .map(|secret| secret.id.as_bytes())
                    .unwrap_or_default(),
                live_secret_ref.id.as_bytes(),
                &live_bundle_generation.to_be_bytes(),
            ],
        )?;
        let live_stream_revision = match self
            .store
            .append_live_promotion(command, live_snapshot.revision, command_id)
            .await
        {
            Ok(revision) => revision,
            Err(StageStoreError::Conflict) => return Err(StageError::Conflict),
            Err(StageStoreError::Append(message)) | Err(StageStoreError::LiveHistory(message)) => {
                return Err(StageError::OutcomeUnknown(message));
            }
            Err(error) => return Err(StageError::OutcomeUnknown(error.to_string())),
        };
        self.ensure_promoted_closure(staged, &protection, &live_secret_ref, snapshot.revision)
            .await?;
        Ok(PromotionAck {
            protection,
            live_bundle_ref: promoted.live_bundle_ref,
            live_bundle_generation,
            live_stream_revision,
        })
    }

    /// Closes a stage by verified live promotion or terminal discard.
    pub async fn close(
        &self,
        caller: &StageCaller,
        attempt_ref: &AuthorizationAttemptRef,
        staged_bundle_ref: &SecretVersionRef,
        evidence: CloseEvidence,
    ) -> Result<StageClosureAck, StageError> {
        let facts = self.authority.admit(caller, attempt_ref).await?;
        self.ensure_attempt_scope(attempt_ref)?;
        let attempt_id = attempt_ref
            .attempt_id
            .as_option()
            .ok_or_else(|| StageError::Invalid("attempt_id is required".to_owned()))?;
        let staged_ref = staged_secret_ref_for_attempt(attempt_id);
        if staged_bundle_ref.secret.as_option() != Some(&staged_ref) || staged_bundle_ref.version != 1 {
            return Err(StageError::NotFound);
        }
        let snapshot = self.store.load_by_secret_ref(&staged_ref).await?;
        let staged = snapshot.present().ok_or(StageError::NotFound)?;
        if &staged.attempt_ref != attempt_ref {
            return Err(StageError::Denied);
        }
        if staged.lifecycle != StagedLifecycle::Staged {
            return self.existing_closure(staged, &snapshot, evidence);
        }
        let outcome = match evidence {
            CloseEvidence::Promotion(protection) => {
                if staged
                    .protection
                    .as_ref()
                    .and_then(|existing| existing.binding.as_option())
                    != protection.binding.as_option()
                {
                    return Err(StageError::Refused(
                        "the close protection is not the staged protection".to_owned(),
                    ));
                }
                let live_secret_ref = self.target_live_ref(&facts.target)?;
                let live = self
                    .store
                    .find_live_promotion(&live_secret_ref, &protection)
                    .await?
                    .ok_or_else(|| StageError::Refused("the live promotion is not committed".to_owned()))?;
                CloseStageOutcome::Promoted {
                    promoted_to: live.secret_ref,
                    protection,
                }
            }
            CloseEvidence::Discard(discard) => {
                if staged.protection.is_some() {
                    return Err(StageError::Refused("a protected stage cannot be discarded".to_owned()));
                }
                let terminal = facts.terminal.as_ref().ok_or_else(|| {
                    StageError::Refused("the attempt has no authoritative terminal observation".to_owned())
                })?;
                if discard.attempt_ref.as_option() != Some(&staged.attempt_ref)
                    || discard.terminal_attempt_revision != terminal.revision
                    || discard.terminal_outcome.as_known() != Some(terminal.outcome)
                {
                    return Err(StageError::Refused(
                        "the discard evidence is not the attempt's terminal revision".to_owned(),
                    ));
                }
                CloseStageOutcome::Discarded {
                    reason: discard_reason(terminal.outcome)?,
                    evidence: discard,
                }
            }
        };
        let command = CloseStageCommand {
            stream_id: snapshot.stream_id.clone(),
            secret_ref: staged_ref,
            resource_parent: staged.resource_parent.clone(),
            outcome,
        };
        let command_id = command_id(
            CLOSE_COMMAND_NAMESPACE,
            &[
                b"close",
                staged.secret_ref.id.as_bytes(),
                &staged.current_version().version.to_be_bytes(),
            ],
        )?;
        let revision = match self.store.close(command, command_id, snapshot.revision).await {
            Ok(revision) => revision,
            Err(StageStoreError::Conflict) => return Err(StageError::Conflict),
            Err(error) => return Err(error.into()),
        };
        let _ = self.cleanup_staged_material(staged).await;
        Ok(StageClosureAck {
            attempt_ref: attempt_ref.clone(),
            staged_bundle_ref: staged_bundle_ref.clone(),
            stage_stream_revision: revision,
        })
    }

    /// Convenience for terminal discard.
    pub async fn discard(
        &self,
        caller: &StageCaller,
        attempt_ref: &AuthorizationAttemptRef,
        staged_bundle_ref: &SecretVersionRef,
        terminal_attempt_revision: u64,
        terminal_outcome: StageDiscardTerminalOutcome,
    ) -> Result<StageClosureAck, StageError> {
        let evidence = StageDiscardEvidence {
            attempt_ref: MessageField::some(attempt_ref.clone()),
            terminal_attempt_revision,
            terminal_outcome: terminal_outcome.into(),
        };
        self.close(caller, attempt_ref, staged_bundle_ref, CloseEvidence::Discard(evidence))
            .await
    }

    fn project_parent(&self) -> Result<&ProjectResourceParent, StageError> {
        match self.store.resource_parent().scope.as_ref() {
            Some(credential_resource_parent::Scope::Project(project)) => Ok(project),
            _ => Err(StageError::Invalid(
                "staged custody requires a project resource parent".to_owned(),
            )),
        }
    }

    fn ensure_attempt_scope(&self, attempt_ref: &AuthorizationAttemptRef) -> Result<(), StageError> {
        if attempt_ref.resource_parent.as_option() != Some(self.project_parent()?) {
            return Err(StageError::Denied);
        }
        Ok(())
    }

    async fn live_target(&self, target: &StageTarget) -> Result<(SecretRef, u64), StageError> {
        match target {
            StageTarget::Fresh { connection_id } => {
                Ok((live_secret_ref_for_connection(self.project_parent()?, connection_id), 1))
            }
            StageTarget::Reconnect { live_secret_ref, .. } => {
                let snapshot = self
                    .store
                    .history()
                    .load(live_secret_ref)
                    .await
                    .map_err(|error| StageError::Unavailable(error.to_string()))?;
                let current = snapshot
                    .present()
                    .ok_or_else(|| StageError::Refused("the live token set does not exist".to_owned()))?;
                if current.kind.as_known() != Some(CredentialKind::OauthTokenSet)
                    || current.purpose.as_known() != Some(CredentialPurpose::Live)
                    || !matches!(
                        current.lifecycle.as_known(),
                        Some(CredentialLifecycle::Active | CredentialLifecycle::Unusable)
                    )
                {
                    return Err(StageError::Refused(
                        "the live credential is not an OAuth token set".to_owned(),
                    ));
                }
                let generation = current
                    .bundle_generation
                    .unwrap_or_default()
                    .checked_add(1)
                    .ok_or_else(|| StageError::Invalid("live bundle generation is exhausted".to_owned()))?;
                Ok((live_secret_ref.clone(), generation))
            }
        }
    }

    fn target_live_ref(&self, target: &StageTarget) -> Result<SecretRef, StageError> {
        match target {
            StageTarget::Fresh { connection_id } => {
                Ok(live_secret_ref_for_connection(self.project_parent()?, connection_id))
            }
            StageTarget::Reconnect { live_secret_ref, .. } => Ok(live_secret_ref.clone()),
        }
    }

    fn verify_activation(
        &self,
        activation: &CommittedActivation,
        facts: &AttemptStageFacts,
        attempt_id: &AuthorizationAttemptId,
        connection_id: &ConnectionId,
        protection: &StagePromotionProtection,
    ) -> Result<(), StageError> {
        if &activation.attempt_id != attempt_id
            || &activation.connection_id != connection_id
            || activation.authorization_generation != facts.target.authorization_generation()
            || &activation.protection != protection
        {
            return Err(StageError::Refused(
                "the committed activation does not match the protection".to_owned(),
            ));
        }
        match &facts.target {
            StageTarget::Fresh { .. } => {
                if activation.live_secret_ref != live_secret_ref_for_connection(self.project_parent()?, connection_id)
                    || activation.authorization_generation != 1
                {
                    return Err(StageError::Refused(
                        "the activation does not name the custody-issued live token set".to_owned(),
                    ));
                }
            }
            StageTarget::Reconnect { live_secret_ref, .. } => {
                if &activation.live_secret_ref != live_secret_ref {
                    return Err(StageError::Refused(
                        "the activation does not advance the existing live token set".to_owned(),
                    ));
                }
            }
        }
        Ok(())
    }

    async fn ensure_promoted_closure(
        &self,
        staged: &StagedCredential,
        protection: &StagePromotionProtection,
        promoted_to: &SecretRef,
        expected_revision: Option<trogon_decider_runtime::StreamPosition>,
    ) -> Result<(), StageError> {
        if staged.lifecycle != StagedLifecycle::Staged {
            if staged.lifecycle == StagedLifecycle::Retired && staged.promoted_to.as_ref() == Some(promoted_to) {
                let _ = self.cleanup_staged_material(staged).await;
            }
            return Ok(());
        }
        let command = CloseStageCommand {
            stream_id: credential_history_stream_id(self.store.resource_parent(), &staged.secret_ref)
                .map_err(|error| StageError::Invalid(error.to_string()))?,
            secret_ref: staged.secret_ref.clone(),
            resource_parent: staged.resource_parent.clone(),
            outcome: CloseStageOutcome::Promoted {
                promoted_to: promoted_to.clone(),
                protection: protection.clone(),
            },
        };
        let command_id = command_id(
            CLOSE_COMMAND_NAMESPACE,
            &[b"close-promoted", staged.secret_ref.id.as_bytes()],
        )?;
        match self.store.close(command, command_id, expected_revision).await {
            Ok(_) => {
                let _ = self.cleanup_staged_material(staged).await;
                Ok(())
            }
            Err(StageStoreError::Conflict) => Err(StageError::Conflict),
            Err(error) => Err(error.into()),
        }
    }

    fn existing_closure(
        &self,
        staged: &StagedCredential,
        snapshot: &super::store::StageSnapshot,
        evidence: CloseEvidence,
    ) -> Result<StageClosureAck, StageError> {
        let matches = match (&staged.lifecycle, evidence) {
            (StagedLifecycle::Retired | StagedLifecycle::Destroyed, CloseEvidence::Promotion(protection)) => {
                staged.protection.as_ref() == Some(&protection)
                    && staged.promoted_to.is_some()
                    && snapshot.closure_revision.is_some()
            }
            (StagedLifecycle::Retired | StagedLifecycle::Destroyed, CloseEvidence::Discard(discard)) => {
                staged.discard.as_ref().is_some_and(|existing| {
                    existing.evidence == discard && existing.reason != StageDiscardReason::Unspecified
                }) && snapshot.closure_revision.is_some()
            }
            _ => false,
        };
        if !matches {
            return Err(StageError::Refused(
                "the stage is already closed with a different outcome".to_owned(),
            ));
        }
        Ok(StageClosureAck {
            attempt_ref: staged.attempt_ref.clone(),
            staged_bundle_ref: staged.current_version(),
            stage_stream_revision: snapshot
                .closure_revision
                .or_else(|| snapshot.revision_u64())
                .unwrap_or_default(),
        })
    }

    async fn cleanup_staged_material(&self, staged: &StagedCredential) -> Result<(), StageError> {
        let staged_ref = staged.current_version();
        match self.material.destroy(&staged_ref).await {
            Ok(()) => {
                let command = DestroyStageMaterialCommand {
                    stream_id: credential_history_stream_id(self.store.resource_parent(), &staged.secret_ref)
                        .map_err(|error| StageError::Invalid(error.to_string()))?,
                    secret_ref: staged.secret_ref.clone(),
                    resource_parent: staged.resource_parent.clone(),
                };
                if let Ok(command_id) = command_id(
                    DESTROY_COMMAND_NAMESPACE,
                    &[b"destroy-stage", staged.secret_ref.id.as_bytes()],
                ) {
                    let _ = self.store.destroy(command, command_id, None).await;
                }
            }
            Err(_) => {
                let command = RecordStageCleanupDebtCommand {
                    stream_id: credential_history_stream_id(self.store.resource_parent(), &staged.secret_ref)
                        .map_err(|error| StageError::Invalid(error.to_string()))?,
                    secret_ref: staged.secret_ref.clone(),
                    resource_parent: staged.resource_parent.clone(),
                    kind: CleanupObligationKind::MaterialUndestroyed,
                };
                if let Ok(command_id) = command_id(
                    CLEANUP_COMMAND_NAMESPACE,
                    &[b"cleanup-stage", staged.secret_ref.id.as_bytes()],
                ) {
                    let _ = self.store.record_cleanup_debt(command, command_id, None).await;
                }
            }
        }
        Ok(())
    }
}

/// The evidence a caller supplies to close a stage.
#[derive(Clone, Debug, PartialEq)]
pub enum CloseEvidence {
    Promotion(StagePromotionProtection),
    Discard(StageDiscardEvidence),
}

fn discard_reason(outcome: StageDiscardTerminalOutcome) -> Result<StageDiscardReason, StageError> {
    match outcome {
        StageDiscardTerminalOutcome::Failed => Ok(StageDiscardReason::AttemptFailed),
        StageDiscardTerminalOutcome::Expired => Ok(StageDiscardReason::AttemptExpired),
        StageDiscardTerminalOutcome::Cancelled => Ok(StageDiscardReason::AttemptAborted),
        StageDiscardTerminalOutcome::Unspecified => {
            Err(StageError::Invalid("terminal outcome is unspecified".to_owned()))
        }
    }
}
