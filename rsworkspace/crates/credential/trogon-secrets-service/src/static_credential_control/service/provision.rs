use buffa::MessageField;
use trogonai_proto::connections::control::v1alpha1::{ControlFailureReason, ControlRequestPhase, ControlRequestRecord};
use trogonai_proto::connections::resources::v1alpha1::ConnectionResourceName;
use trogonai_proto::connections::types::v1alpha1::{ConnectionId, ConnectionOwner, connection_owner};
use trogonai_proto::secrets::broker::v1alpha1::StaticCredentialKind;
use trogonai_proto::secrets::v1alpha1::SecretVersionRef;

use super::{
    PreparedRequest, QualificationStep, StaticControlDependencyProvider, StaticControlError,
    StaticCredentialControlService, connection_ref, provisioning_ref, static_configuration,
};
use crate::static_credential_control::{
    ActivateStaticConnection, ReserveStaticConnection, StaticAction, StaticCandidateMaterial, StaticCandidateWrite,
    StaticConnectionActivator, StaticConnectionReserver, StaticCredentialHistory, StaticCredentialHistoryWrite,
    StaticReleaseReader, resolve_static_profile,
};

impl<D> StaticCredentialControlService<D>
where
    D: StaticControlDependencyProvider,
{
    pub(super) async fn provision_receipt(
        &self,
        prepared: &mut PreparedRequest,
    ) -> Result<ControlRequestRecord, StaticControlError> {
        if let Some(receipt) = super::terminal_receipt(prepared)? {
            return Ok(receipt);
        }
        let StaticAction::Provision(intent) = prepared.action.clone() else {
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
        if prepared.admitted.material.kind() == StaticCredentialKind::Basic {
            return self
                .fail(prepared, &owner, ControlFailureReason::UnsupportedMethod)
                .await;
        }
        let release_ref = intent
            .connector_release
            .as_option()
            .ok_or(StaticControlError::Malformed)?;
        let release = match self.deps.releases().release(release_ref).await {
            Ok(release) => release,
            Err(error) => return self.release_failure(prepared, &owner, error).await,
        };
        let kind = intent.kind.as_known().ok_or(StaticControlError::Malformed)?;
        let profile = match resolve_static_profile(kind, &release) {
            Ok(profile) => profile,
            Err(_) => {
                return self
                    .fail(prepared, &owner, ControlFailureReason::ResourceNotAvailable)
                    .await;
            }
        };
        let configuration = match static_configuration(&release.reference, profile.actor_subject_kind, profile.kind) {
            Ok(configuration) => configuration,
            Err(_) => {
                return self
                    .fail(prepared, &owner, ControlFailureReason::ResourceNotAvailable)
                    .await;
            }
        };
        let connection_id = ConnectionId {
            value: prepared.key.connection_id(),
        };
        let reserved = match self
            .deps
            .connections()
            .reserve(ReserveStaticConnection {
                request_key: prepared.key.clone(),
                connection_id: connection_id.clone(),
                parent: prepared.admitted.project.clone(),
                connector_release: release.reference.clone(),
            })
            .await
        {
            Ok(reserved) => reserved,
            Err(error) => return self.connection_failure(prepared, &owner, error).await,
        };
        let connection = ConnectionResourceName {
            resource_parent: MessageField::some(prepared.admitted.project.clone()),
            connection_id: MessageField::some(connection_id.clone()),
        };
        let connection_ref = connection_ref(&connection, &configuration, &release.reference)?;
        let candidate = prepared
            .entry
            .record
            .reservation
            .candidate
            .as_option()
            .cloned()
            .ok_or(StaticControlError::Internal)?;
        let version = SecretVersionRef {
            secret: MessageField::some(candidate.clone()),
            version: 1,
        };
        let material_context = StaticCandidateWrite {
            admitted: super::AdmittedStaticCredential {
                tenant_id: prepared.admitted.tenant_id.clone(),
                connection_ref: connection_ref.clone(),
                role: profile.role.clone(),
                kind: profile.kind,
                binding_generation: 1,
                authorization_generation: 1,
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
            kind: profile.kind,
            version,
        };
        if let Err(error) = self.deps.history().ensure_established(history).await {
            return self.history_failure(prepared, &owner, error).await;
        }
        let owner_record = ConnectionOwner {
            owner: Some(connection_owner::Owner::Project(Box::new(
                trogonai_proto::connections::types::v1alpha1::ProjectOwner {
                    project_id: prepared.admitted.project.project_id.clone(),
                },
            ))),
        };
        let provisioning = provisioning_ref(&prepared.key, &connection_ref, 1, owner_record);
        let qualified = match self.qualify(prepared, &provisioning).await? {
            QualificationStep::Qualified(qualified) => qualified,
            QualificationStep::Pending => {
                let receipt = self.receipt_for(prepared, ControlRequestPhase::Accepted, None, Some(connection))?;
                self.release(prepared, &owner, receipt).await?;
                return Ok(prepared.entry.record.receipt.clone());
            }
            QualificationStep::OutcomeUnknown => {
                let receipt =
                    self.receipt_for(prepared, ControlRequestPhase::OutcomeUnknown, None, Some(connection))?;
                self.release(prepared, &owner, receipt.clone()).await?;
                return Ok(receipt);
            }
            QualificationStep::Failed => {
                return self
                    .fail(prepared, &owner, ControlFailureReason::AuthorizationFailed)
                    .await;
            }
        };
        let authorization = qualified.authorization;
        let Some(binding) = super::unique_binding(&authorization.bindings, &profile.role) else {
            return self
                .fail(prepared, &owner, ControlFailureReason::AuthorizationFailed)
                .await;
        };
        if authorization.bindings.len() != 1
            || binding.secret_ref.as_option() != Some(&candidate)
            || binding.binding_generation != 1
            || binding.borrowed
            || authorization.authorization_generation != 1
            || authorization.provider_account.is_unset()
            || authorization.account_claim_id.is_unset()
        {
            return self
                .fail(prepared, &owner, ControlFailureReason::AuthorizationFailed)
                .await;
        }
        if let Err(error) = self
            .deps
            .connections()
            .activate(ActivateStaticConnection {
                request_key: prepared.key.clone(),
                connection_id,
                parent: prepared.admitted.project.clone(),
                revision: reserved.revision,
                configuration,
                authorization,
            })
            .await
        {
            return self.connection_failure(prepared, &owner, error).await;
        }
        let receipt = self.receipt_for(prepared, ControlRequestPhase::Committed, None, Some(connection))?;
        self.settle(prepared, &owner, receipt.clone()).await?;
        Ok(receipt)
    }
}
