use buffa::MessageField;
use trogonai_proto::connections::control::v1alpha1::{ControlFailureReason, ControlRequestPhase, ControlRequestRecord};
use trogonai_proto::connections::types::v1alpha1::CredentialBinding;
use trogonai_proto::secrets::v1alpha1::SecretVersionRef;

use super::{
    PreparedRequest, QualificationStep, StaticControlDependencyProvider, StaticControlError,
    StaticCredentialControlService, binding_matches, connection_ref, provisioning_ref,
};
use crate::static_credential_control::{
    ReplaceStaticBindings, StaticAction, StaticCandidateMaterial, StaticCandidateWrite, StaticConnectionReader,
    StaticCredentialBindingReplacer, StaticCredentialHistory, StaticCredentialHistoryWrite, resolve_static_profile,
};

impl<D> StaticCredentialControlService<D>
where
    D: StaticControlDependencyProvider,
{
    pub(super) async fn replace_receipt(
        &self,
        prepared: &mut PreparedRequest,
    ) -> Result<ControlRequestRecord, StaticControlError> {
        if let Some(receipt) = super::terminal_receipt(prepared)? {
            return Ok(receipt);
        }
        let StaticAction::Replace(intent) = prepared.action.clone() else {
            return Err(StaticControlError::Internal);
        };
        let intent = &intent;
        let Some(owner) = self.claim(prepared).await? else {
            return Ok(prepared.entry.record.receipt.clone());
        };
        if prepared.admission == crate::static_credential_control::ReservationAdmission::Created
            && !self.issuance_window(prepared)
        {
            return self.fail(prepared, &owner, ControlFailureReason::RequestExpired).await;
        }
        let resource = intent.resource.as_option().ok_or(StaticControlError::Malformed)?;
        let connection_id = resource
            .connection_id
            .as_option()
            .cloned()
            .ok_or(StaticControlError::Malformed)?;
        let parent = resource
            .resource_parent
            .as_option()
            .cloned()
            .ok_or(StaticControlError::Malformed)?;
        let expected_revision = intent
            .mutation
            .as_option()
            .and_then(|mutation| mutation.expected_revision)
            .filter(|revision| *revision > 0)
            .ok_or(StaticControlError::Malformed)?;
        let existing = match self.deps.connections().load(&connection_id, &parent).await {
            Ok(existing) => existing,
            Err(error) => return self.connection_failure(prepared, &owner, error).await,
        };
        let candidate = prepared
            .entry
            .record
            .reservation
            .candidate
            .as_option()
            .cloned()
            .ok_or(StaticControlError::Internal)?;
        if existing.revision != expected_revision {
            if binding_matches(&existing.authorization.bindings, &existing.role, &candidate) {
                let receipt =
                    self.receipt_for(prepared, ControlRequestPhase::Committed, None, Some(resource.clone()))?;
                self.settle(prepared, &owner, receipt.clone()).await?;
                return Ok(receipt);
            }
            return self
                .fail(prepared, &owner, ControlFailureReason::RevisionConflict)
                .await;
        }
        let profile = match resolve_static_profile(existing.kind, &existing.release) {
            Ok(profile) => profile,
            Err(_) => {
                return self
                    .fail(prepared, &owner, ControlFailureReason::ResourceNotAvailable)
                    .await;
            }
        };
        if profile.role != existing.role || prepared.admitted.material.kind() != existing.kind {
            return self
                .fail(prepared, &owner, ControlFailureReason::UnsupportedMethod)
                .await;
        }
        let old_binding = match super::unique_binding(&existing.authorization.bindings, &existing.role) {
            Some(binding) => binding.clone(),
            None => {
                return self
                    .fail(prepared, &owner, ControlFailureReason::ResourceNotAvailable)
                    .await;
            }
        };
        let next_binding_generation = old_binding.binding_generation.saturating_add(1);
        if next_binding_generation == old_binding.binding_generation {
            return self
                .fail(prepared, &owner, ControlFailureReason::RevisionConflict)
                .await;
        }
        let version = SecretVersionRef {
            secret: MessageField::some(candidate.clone()),
            version: 1,
        };
        let connection_ref = connection_ref(resource, &existing.configuration, &existing.release.reference)?;
        let material_context = StaticCandidateWrite {
            admitted: super::AdmittedStaticCredential {
                tenant_id: prepared.admitted.tenant_id.clone(),
                connection_ref: connection_ref.clone(),
                role: existing.role.clone(),
                kind: existing.kind,
                binding_generation: next_binding_generation,
                authorization_generation: existing.authorization.authorization_generation,
            },
            version: version.clone(),
            correlation_id: super::store_correlation(&prepared.action)?,
        };
        if let Err(error) = self
            .deps
            .materials()
            .ensure(
                &prepared.entry.record.reservation,
                &prepared.admitted.material,
                &material_context,
            )
            .await
        {
            return self.material_failure(prepared, &owner, error).await;
        }
        let history = StaticCredentialHistoryWrite {
            request_key: prepared.key.clone(),
            reservation: prepared.entry.record.reservation.clone(),
            kind: existing.kind,
            version,
        };
        if let Err(error) = self.deps.history().ensure_established(history).await {
            return self.history_failure(prepared, &owner, error).await;
        }
        let provisioning = provisioning_ref(
            &prepared.key,
            &connection_ref,
            existing.authorization.authorization_generation,
            existing.owner.clone(),
        );
        let qualified = match self.qualify(prepared, &provisioning).await? {
            QualificationStep::Qualified(qualified) => qualified,
            QualificationStep::Pending => {
                let receipt =
                    self.receipt_for(prepared, ControlRequestPhase::Accepted, None, Some(resource.clone()))?;
                self.release(prepared, &owner, receipt).await?;
                return Ok(prepared.entry.record.receipt.clone());
            }
            QualificationStep::OutcomeUnknown => {
                let receipt = self.receipt_for(
                    prepared,
                    ControlRequestPhase::OutcomeUnknown,
                    None,
                    Some(resource.clone()),
                )?;
                self.release(prepared, &owner, receipt.clone()).await?;
                return Ok(receipt);
            }
            QualificationStep::Failed => {
                return self
                    .fail(prepared, &owner, ControlFailureReason::AuthorizationFailed)
                    .await;
            }
        };
        let qualified_authorization = qualified.authorization;
        let Some(qualified_binding) = super::unique_binding(&qualified_authorization.bindings, &existing.role) else {
            return self
                .fail(prepared, &owner, ControlFailureReason::AuthorizationFailed)
                .await;
        };
        if qualified_binding.secret_ref.as_option() != Some(&candidate)
            || qualified_binding.binding_generation != next_binding_generation
            || qualified_binding.borrowed
            || qualified_authorization.provider_account != existing.authorization.provider_account
            || qualified_authorization.account_claim_id != existing.authorization.account_claim_id
            || qualified_authorization.granted_authority != existing.authorization.granted_authority
            || qualified_authorization.authorization_generation != existing.authorization.authorization_generation
        {
            return self.fail(prepared, &owner, ControlFailureReason::AccountMismatch).await;
        }
        let mut bindings = existing.authorization.bindings.clone();
        let Some(binding) = bindings
            .iter_mut()
            .find(|binding| binding.role.as_option() == Some(&existing.role))
        else {
            return self
                .fail(prepared, &owner, ControlFailureReason::ResourceNotAvailable)
                .await;
        };
        *binding = CredentialBinding {
            role: MessageField::some(existing.role.clone()),
            secret_ref: MessageField::some(candidate),
            binding_generation: next_binding_generation,
            borrowed: false,
        };
        let current = match self.deps.connections().load(&connection_id, &parent).await {
            Ok(current) => current,
            Err(error) => return self.connection_failure(prepared, &owner, error).await,
        };
        if current.revision != expected_revision
            || current.configuration != existing.configuration
            || current.authorization != existing.authorization
        {
            return self
                .fail(prepared, &owner, ControlFailureReason::RevisionConflict)
                .await;
        }
        if let Err(error) = self
            .deps
            .connections()
            .replace_bindings(ReplaceStaticBindings {
                request_key: prepared.key.clone(),
                connection_id,
                parent,
                revision: expected_revision,
                bindings,
            })
            .await
        {
            return self.connection_failure(prepared, &owner, error).await;
        }
        let receipt = self.receipt_for(prepared, ControlRequestPhase::Committed, None, Some(resource.clone()))?;
        self.settle(prepared, &owner, receipt.clone()).await?;
        Ok(receipt)
    }
}
