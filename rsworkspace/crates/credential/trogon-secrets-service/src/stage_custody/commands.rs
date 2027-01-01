use buffa::MessageField;
use trogon_decider::{Decider, Decision, Evolve as _, WritePrecondition};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    CredentialResourceParent, StageDiscardEvidence, StagePromotionProtection,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_credentials_proto::v1alpha1::{
    CredentialBundleStaged, CredentialCleanupDebtRecorded, CredentialMaterialDestroyed, CredentialStageDiscarded,
    CredentialStagePromoted, CredentialStagePromotionProtected, MaterialDestroyScope, ProtectStagePromotion,
    StageDiscardReason, StageTokenBundle,
};

use super::error::StageCommandError;
use super::state::StagedCredentialState;
use crate::broker_credential_history::CredentialHistoryEvent;

/// Genesis of a staged stream after the broker wrote the staging path.
#[derive(Clone, Debug)]
pub struct StageTokenBundleCommand {
    pub stream_id: String,
    pub command: StageTokenBundle,
}

impl Decider for StageTokenBundleCommand {
    type StreamId = str;
    type State = StagedCredentialState;
    type Event = CredentialHistoryEvent;
    type DecideError = StageCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.0.is_some() {
            return Err(StageCommandError::AlreadyExists);
        }
        let event = CredentialBundleStaged {
            secret_ref: command.command.secret_ref.clone(),
            attempt_ref: command.command.attempt_ref.clone(),
            connection_id: command.command.connection_id.clone(),
            bundle: command.command.bundle.clone(),
            expires_at: command.command.expires_at.clone(),
            resource_parent: command.command.resource_parent.clone(),
        };
        let event = CredentialHistoryEvent::from(event);
        state.clone().evolve(&event)?;
        Ok(Decision::event(event))
    }
}

/// Records the immutable promotion binding before activation or reconnect.
#[derive(Clone, Debug)]
pub struct ProtectStagePromotionCommand {
    pub stream_id: String,
    pub command: ProtectStagePromotion,
}

impl Decider for ProtectStagePromotionCommand {
    type StreamId = str;
    type State = StagedCredentialState;
    type Event = CredentialHistoryEvent;
    type DecideError = StageCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let event = CredentialStagePromotionProtected {
            secret_ref: command.command.secret_ref.clone(),
            binding: command.command.binding.clone(),
            resource_parent: command.command.resource_parent.clone(),
        };
        let event = CredentialHistoryEvent::from(event);
        state.clone().evolve(&event)?;
        Ok(Decision::event(event))
    }
}

/// The two ways a stage can close.
#[derive(Clone, Debug, PartialEq)]
pub enum CloseStageOutcome {
    Promoted {
        promoted_to: SecretRef,
        protection: StagePromotionProtection,
    },
    Discarded {
        reason: StageDiscardReason,
        evidence: StageDiscardEvidence,
    },
}

/// Closes a stage as promoted or discarded.
#[derive(Clone, Debug)]
pub struct CloseStageCommand {
    pub stream_id: String,
    pub secret_ref: SecretRef,
    pub resource_parent: CredentialResourceParent,
    pub outcome: CloseStageOutcome,
}

impl Decider for CloseStageCommand {
    type StreamId = str;
    type State = StagedCredentialState;
    type Event = CredentialHistoryEvent;
    type DecideError = StageCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let event = match &command.outcome {
            CloseStageOutcome::Promoted {
                promoted_to,
                protection,
            } => CredentialHistoryEvent::from(CredentialStagePromoted {
                secret_ref: MessageField::some(command.secret_ref.clone()),
                promoted_to: MessageField::some(promoted_to.clone()),
                resource_parent: MessageField::some(command.resource_parent.clone()),
                promotion_protection: MessageField::some(protection.clone()),
            }),
            CloseStageOutcome::Discarded { reason, evidence } => {
                CredentialHistoryEvent::from(CredentialStageDiscarded {
                    secret_ref: MessageField::some(command.secret_ref.clone()),
                    reason: (*reason).into(),
                    resource_parent: MessageField::some(command.resource_parent.clone()),
                    discard_evidence: MessageField::some(evidence.clone()),
                })
            }
        };
        state.clone().evolve(&event)?;
        Ok(Decision::event(event))
    }
}

/// Marks a closed staged stream destroyed after its versions were destroyed.
#[derive(Clone, Debug)]
pub struct DestroyStageMaterialCommand {
    pub stream_id: String,
    pub secret_ref: SecretRef,
    pub resource_parent: CredentialResourceParent,
}

impl Decider for DestroyStageMaterialCommand {
    type StreamId = str;
    type State = StagedCredentialState;
    type Event = CredentialHistoryEvent;
    type DecideError = StageCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let event = CredentialHistoryEvent::from(CredentialMaterialDestroyed {
            secret_ref: MessageField::some(command.secret_ref.clone()),
            scope: MaterialDestroyScope::AllVersions.into(),
            resource_parent: MessageField::some(command.resource_parent.clone()),
        });
        state.clone().evolve(&event)?;
        Ok(Decision::event(event))
    }
}

/// Records a durable cleanup obligation against a staged stream.
#[derive(Clone, Debug)]
pub struct RecordStageCleanupDebtCommand {
    pub stream_id: String,
    pub secret_ref: SecretRef,
    pub resource_parent: CredentialResourceParent,
    pub kind: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::CleanupObligationKind,
}

impl Decider for RecordStageCleanupDebtCommand {
    type StreamId = str;
    type State = StagedCredentialState;
    type Event = CredentialHistoryEvent;
    type DecideError = StageCommandError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state
            .0
            .as_ref()
            .is_some_and(|staged| staged.cleanup_debt.iter().any(|existing| existing == &command.kind))
        {
            return Err(StageCommandError::AlreadyApplied);
        }
        let event = CredentialHistoryEvent::from(CredentialCleanupDebtRecorded {
            secret_ref: MessageField::some(command.secret_ref.clone()),
            kind: command.kind.into(),
            resource_parent: MessageField::some(command.resource_parent.clone()),
        });
        state.clone().evolve(&event)?;
        Ok(Decision::event(event))
    }
}
