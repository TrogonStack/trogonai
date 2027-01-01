use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionResourceName;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProvisioningRef;
use trogonai_connections_proto::control::v1alpha1::{ControlFailureReason, ControlRequestPhase, ControlRequestRecord};

use super::{
    PreparedRequest, QualificationStep, QualifiedAuthorization, StaticConnectionPortError,
    StaticControlDependencyProvider, StaticControlError, StaticCredentialControlService, receipt,
};
use crate::static_credential_control::{
    QualificationOutcome, ReservationClaim, StaticCandidateMaterialError, StaticConnectionQualification,
    StaticCredentialHistoryError, StaticReleasePortError,
};

impl<D> StaticCredentialControlService<D>
where
    D: StaticControlDependencyProvider,
{
    pub(super) async fn claim(&self, prepared: &mut PreparedRequest) -> Result<Option<Vec<u8>>, StaticControlError> {
        let mut owner = vec![0u8; 16];
        SystemRandom::new()
            .fill(&mut owner)
            .map_err(|_| StaticControlError::Internal)?;
        match self
            .reservations
            .claim(
                &prepared.key,
                &prepared.entry,
                &owner,
                self.now_seconds()?,
                super::RESERVATION_LEASE_SECONDS,
            )
            .await
            .map_err(|_| StaticControlError::Unavailable)?
        {
            ReservationClaim::Claimed(entry) => {
                prepared.entry = *entry;
                Ok(Some(owner))
            }
            ReservationClaim::NotClaimed(entry) => {
                prepared.entry = *entry;
                Ok(None)
            }
        }
    }

    pub(super) async fn release(
        &self,
        prepared: &PreparedRequest,
        owner: &[u8],
        receipt: ControlRequestRecord,
    ) -> Result<(), StaticControlError> {
        self.reservations
            .release(&prepared.key, &prepared.entry, owner, receipt)
            .await
            .map_err(|_| StaticControlError::Unavailable)
    }

    pub(super) async fn settle(
        &self,
        prepared: &PreparedRequest,
        owner: &[u8],
        receipt: ControlRequestRecord,
    ) -> Result<(), StaticControlError> {
        self.reservations
            .settle(&prepared.key, &prepared.entry, owner, receipt)
            .await
            .map_err(|_| StaticControlError::Unavailable)
    }

    pub(super) async fn fail(
        &self,
        prepared: &PreparedRequest,
        owner: &[u8],
        reason: ControlFailureReason,
    ) -> Result<ControlRequestRecord, StaticControlError> {
        let receipt = self.receipt_for(prepared, ControlRequestPhase::Failed, Some(reason), None)?;
        self.settle(prepared, owner, receipt.clone()).await?;
        Ok(receipt)
    }

    pub(super) async fn release_failure(
        &self,
        prepared: &PreparedRequest,
        owner: &[u8],
        error: StaticReleasePortError,
    ) -> Result<ControlRequestRecord, StaticControlError> {
        match error {
            StaticReleasePortError::Denied => {
                self.fail(prepared, owner, ControlFailureReason::ResourceNotAvailable)
                    .await
            }
            StaticReleasePortError::Unavailable => {
                let receipt = prepared.entry.record.receipt.clone();
                self.release(prepared, owner, receipt).await?;
                Err(StaticControlError::Unavailable)
            }
        }
    }

    pub(super) async fn material_failure(
        &self,
        prepared: &PreparedRequest,
        owner: &[u8],
        error: StaticCandidateMaterialError,
    ) -> Result<ControlRequestRecord, StaticControlError> {
        match error {
            StaticCandidateMaterialError::BasicStorageNotPinned => {
                self.fail(prepared, owner, ControlFailureReason::UnsupportedMethod)
                    .await
            }
            StaticCandidateMaterialError::Conflict => {
                self.fail(prepared, owner, ControlFailureReason::IdempotencyConflict)
                    .await
            }
            StaticCandidateMaterialError::Integrity => {
                self.fail(prepared, owner, ControlFailureReason::Unavailable).await
            }
            StaticCandidateMaterialError::Unavailable | StaticCandidateMaterialError::OutcomeUnknown => {
                let receipt = prepared.entry.record.receipt.clone();
                self.release(prepared, owner, receipt).await?;
                Err(StaticControlError::Unavailable)
            }
        }
    }

    pub(super) async fn history_failure(
        &self,
        prepared: &PreparedRequest,
        owner: &[u8],
        error: StaticCredentialHistoryError,
    ) -> Result<ControlRequestRecord, StaticControlError> {
        match error {
            StaticCredentialHistoryError::Conflict => {
                self.fail(prepared, owner, ControlFailureReason::IdempotencyConflict)
                    .await
            }
            StaticCredentialHistoryError::Integrity => {
                self.fail(prepared, owner, ControlFailureReason::Unavailable).await
            }
            StaticCredentialHistoryError::Unavailable => {
                let receipt = prepared.entry.record.receipt.clone();
                self.release(prepared, owner, receipt).await?;
                Err(StaticControlError::Unavailable)
            }
        }
    }

    pub(super) async fn connection_failure(
        &self,
        prepared: &PreparedRequest,
        owner: &[u8],
        error: StaticConnectionPortError,
    ) -> Result<ControlRequestRecord, StaticControlError> {
        let reason = match error {
            StaticConnectionPortError::Denied => Some(ControlFailureReason::ResourceNotAvailable),
            StaticConnectionPortError::RevisionConflict => Some(ControlFailureReason::RevisionConflict),
            StaticConnectionPortError::Conflict => Some(ControlFailureReason::IdempotencyConflict),
            StaticConnectionPortError::Integrity => Some(ControlFailureReason::Unavailable),
            StaticConnectionPortError::Unavailable => None,
        };
        match reason {
            Some(reason) => self.fail(prepared, owner, reason).await,
            None => {
                let receipt = prepared.entry.record.receipt.clone();
                self.release(prepared, owner, receipt).await?;
                Err(StaticControlError::Unavailable)
            }
        }
    }

    pub(super) fn receipt_for(
        &self,
        prepared: &PreparedRequest,
        phase: ControlRequestPhase,
        failure: Option<ControlFailureReason>,
        connection: Option<ConnectionResourceName>,
    ) -> Result<ControlRequestRecord, StaticControlError> {
        let connection = match connection {
            Some(connection) => connection,
            None => super::reservation_connection(&prepared.entry.record.reservation)?,
        };
        receipt(
            super::action_request_id(&prepared.action)?,
            &prepared.action,
            phase,
            &connection,
            &prepared.admitted.project,
            prepared
                .entry
                .record
                .receipt
                .accepted_at
                .as_option()
                .ok_or(StaticControlError::Internal)?
                .seconds,
            failure,
        )
    }

    pub(super) async fn qualify(
        &self,
        prepared: &PreparedRequest,
        provisioning: &ProvisioningRef,
    ) -> Result<QualificationStep, StaticControlError> {
        let status = match self
            .deps
            .qualification()
            .get(provisioning)
            .await
            .map_err(|_| StaticControlError::Unavailable)?
        {
            Some(status) => status,
            None => self
                .deps
                .qualification()
                .qualify(provisioning, &prepared.entry.record.reservation)
                .await
                .map_err(|_| StaticControlError::Unavailable)?,
        };
        let outcome = QualificationOutcome::classify(status, provisioning).map_err(|_| StaticControlError::Internal)?;
        Ok(match outcome {
            QualificationOutcome::Qualified(qualified) => {
                let now = self.now_seconds()?;
                let valid_until = qualified.valid_until.as_option().ok_or(StaticControlError::Internal)?;
                let authorization = qualified
                    .authorization
                    .as_option()
                    .cloned()
                    .ok_or(StaticControlError::Internal)?;
                if qualified.registry_epoch == 0
                    || qualified.registry_revision == 0
                    || valid_until.seconds <= now
                    || authorization.provisioning.as_option() != Some(provisioning)
                    || authorization.authorization_generation != provisioning.authorization_generation
                {
                    return Err(StaticControlError::Internal);
                }
                QualificationStep::Qualified(Box::new(QualifiedAuthorization { authorization }))
            }
            QualificationOutcome::Pending => QualificationStep::Pending,
            QualificationOutcome::OutcomeUnknown => QualificationStep::OutcomeUnknown,
            QualificationOutcome::Failed => QualificationStep::Failed,
        })
    }
}
