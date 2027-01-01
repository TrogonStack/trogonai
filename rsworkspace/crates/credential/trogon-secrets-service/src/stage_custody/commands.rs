use buffa::MessageField;
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    CleanupObligationKind, CredentialResourceParent, StageDiscardEvidence, StagePromotionProtection,
};
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_credentials_proto::v1alpha1::{
    CredentialBundleStaged, CredentialCleanupDebtRecorded, CredentialMaterialDestroyed, CredentialStageDiscarded,
    CredentialStagePromoted, CredentialStagePromotionProtected, MaterialDestroyScope, ProtectStagePromotion,
    StageDiscardReason, StageTokenBundle,
};

use super::error::StageCommandError;
use super::state::{
    StagedCredential, StagedCredentialState, require_binding, require_discard, require_genesis, require_promotion,
};
use crate::broker_credential_history::{CredentialHistoryEvent, credential_history_stream_id};

fn stage_stream(parent: &CredentialResourceParent, secret: &SecretRef) -> Result<String, StageCommandError> {
    credential_history_stream_id(parent, secret).map_err(|error| StageCommandError::Invalid(error.to_string()))
}

/// Genesis of a staged stream after the broker wrote the staging path.
#[derive(Clone, Debug)]
pub struct StageTokenBundleCommand {
    stream_id: String,
    event: CredentialBundleStaged,
}

impl StageTokenBundleCommand {
    pub fn new(parent: &CredentialResourceParent, command: StageTokenBundle) -> Result<Self, StageCommandError> {
        let event = CredentialBundleStaged {
            secret_ref: command.secret_ref,
            attempt_ref: command.attempt_ref,
            connection_id: command.connection_id,
            bundle: command.bundle,
            expires_at: command.expires_at,
            resource_parent: command.resource_parent,
        };
        require_genesis(&event)?;
        if event.resource_parent.as_option() != Some(parent) {
            return Err(StageCommandError::ScopeMismatch);
        }
        if *event.secret_ref != super::staged_secret_ref_for_attempt(&event.attempt_ref.attempt_id) {
            return Err(StageCommandError::Invalid(
                "staged SecretRef is not derived from the attempt".to_owned(),
            ));
        }
        Ok(Self {
            stream_id: stage_stream(parent, &event.secret_ref)?,
            event,
        })
    }

    pub(super) fn matches(&self, staged: &StagedCredential) -> bool {
        self.event.attempt_ref.as_option() == Some(&staged.attempt_ref)
            && self.event.bundle.as_option() == Some(&staged.bundle)
            && self.event.expires_at.as_option() == Some(&staged.expires_at)
            && self.event.connection_id.as_option() == Some(&staged.connection_id)
    }

    pub(super) fn require_parent(&self, parent: &CredentialResourceParent) -> Result<(), StageCommandError> {
        if self.event.resource_parent.as_option() != Some(parent) {
            return Err(StageCommandError::ScopeMismatch);
        }
        Ok(())
    }

    pub(super) fn staged_ref(&self) -> &SecretRef {
        &self.event.secret_ref
    }

    pub(super) fn attempt_id(&self) -> &str {
        &self.event.attempt_ref.attempt_id.value
    }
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

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.present().is_some() {
            return Err(StageCommandError::AlreadyExists);
        }
        Ok(Decision::event(command.event.clone()))
    }
}

/// Records the immutable promotion binding before activation or reconnect.
#[derive(Clone, Debug)]
pub struct ProtectStagePromotionCommand {
    stream_id: String,
    event: CredentialStagePromotionProtected,
}

impl ProtectStagePromotionCommand {
    pub fn new(parent: &CredentialResourceParent, command: ProtectStagePromotion) -> Result<Self, StageCommandError> {
        if command.resource_parent.as_option() != Some(parent) {
            return Err(StageCommandError::ScopeMismatch);
        }
        let secret = command
            .secret_ref
            .as_option()
            .ok_or_else(|| StageCommandError::Invalid("secret_ref is required".to_owned()))?;
        let binding = command
            .binding
            .as_option()
            .ok_or_else(|| StageCommandError::Invalid("promotion binding is required".to_owned()))?;
        require_binding(binding, secret, parent)?;
        Ok(Self {
            stream_id: stage_stream(parent, secret)?,
            event: CredentialStagePromotionProtected {
                secret_ref: command.secret_ref,
                binding: command.binding,
                resource_parent: command.resource_parent,
            },
        })
    }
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

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let staged = state.present().ok_or(StageCommandError::Missing)?;
        staged.require_scope(
            command.event.secret_ref.as_option(),
            command.event.resource_parent.as_option(),
        )?;
        staged.require_protectable(&command.event.binding)?;
        Ok(Decision::event(command.event.clone()))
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
    stream_id: String,
    secret_ref: SecretRef,
    resource_parent: CredentialResourceParent,
    outcome: CloseStageOutcome,
}

impl CloseStageCommand {
    pub fn new(
        resource_parent: CredentialResourceParent,
        secret_ref: SecretRef,
        outcome: CloseStageOutcome,
    ) -> Result<Self, StageCommandError> {
        let stream_id = stage_stream(&resource_parent, &secret_ref)?;
        match &outcome {
            CloseStageOutcome::Promoted {
                promoted_to,
                protection,
            } => require_promotion(promoted_to, protection, &secret_ref, &resource_parent)?,
            CloseStageOutcome::Discarded { reason, evidence } => require_discard(*reason, evidence, &resource_parent)?,
        }
        Ok(Self {
            stream_id,
            secret_ref,
            resource_parent,
            outcome,
        })
    }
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

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let staged = state.present().ok_or(StageCommandError::Missing)?;
        staged.require_scope(Some(&command.secret_ref), Some(&command.resource_parent))?;
        let event = match &command.outcome {
            CloseStageOutcome::Promoted {
                promoted_to,
                protection,
            } => {
                staged.require_promotable(protection)?;
                CredentialHistoryEvent::from(CredentialStagePromoted {
                    secret_ref: MessageField::some(command.secret_ref.clone()),
                    promoted_to: MessageField::some(promoted_to.clone()),
                    resource_parent: MessageField::some(command.resource_parent.clone()),
                    promotion_protection: MessageField::some(protection.clone()),
                })
            }
            CloseStageOutcome::Discarded { reason, evidence } => {
                staged.require_discardable(evidence)?;
                CredentialHistoryEvent::from(CredentialStageDiscarded {
                    secret_ref: MessageField::some(command.secret_ref.clone()),
                    reason: (*reason).into(),
                    resource_parent: MessageField::some(command.resource_parent.clone()),
                    discard_evidence: MessageField::some(evidence.clone()),
                })
            }
        };
        Ok(Decision::event(event))
    }
}

/// Marks a closed staged stream destroyed after its versions were destroyed.
#[derive(Clone, Debug)]
pub struct DestroyStageMaterialCommand {
    stream_id: String,
    secret_ref: SecretRef,
    resource_parent: CredentialResourceParent,
}

impl DestroyStageMaterialCommand {
    pub fn new(resource_parent: CredentialResourceParent, secret_ref: SecretRef) -> Result<Self, StageCommandError> {
        let stream_id = stage_stream(&resource_parent, &secret_ref)?;
        Ok(Self {
            stream_id,
            secret_ref,
            resource_parent,
        })
    }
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

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let staged = state.present().ok_or(StageCommandError::Missing)?;
        staged.require_scope(Some(&command.secret_ref), Some(&command.resource_parent))?;
        staged.require_retired()?;
        let event = CredentialHistoryEvent::from(CredentialMaterialDestroyed {
            secret_ref: MessageField::some(command.secret_ref.clone()),
            scope: MaterialDestroyScope::AllVersions.into(),
            resource_parent: MessageField::some(command.resource_parent.clone()),
        });
        Ok(Decision::event(event))
    }
}

/// Records a durable cleanup obligation against a staged stream.
#[derive(Clone, Debug)]
pub struct RecordStageCleanupDebtCommand {
    stream_id: String,
    secret_ref: SecretRef,
    resource_parent: CredentialResourceParent,
    kind: CleanupObligationKind,
}

impl RecordStageCleanupDebtCommand {
    pub fn new(
        resource_parent: CredentialResourceParent,
        secret_ref: SecretRef,
        kind: CleanupObligationKind,
    ) -> Result<Self, StageCommandError> {
        let stream_id = stage_stream(&resource_parent, &secret_ref)?;
        if kind == CleanupObligationKind::Unspecified {
            return Err(StageCommandError::Invalid(
                "cleanup obligation kind is unspecified".to_owned(),
            ));
        }
        Ok(Self {
            stream_id,
            secret_ref,
            resource_parent,
            kind,
        })
    }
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

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let staged = state.present().ok_or(StageCommandError::Missing)?;
        staged.require_scope(Some(&command.secret_ref), Some(&command.resource_parent))?;
        if staged.cleanup_debt.contains(&command.kind) {
            return Err(StageCommandError::AlreadyApplied);
        }
        let event = CredentialHistoryEvent::from(CredentialCleanupDebtRecorded {
            secret_ref: MessageField::some(command.secret_ref.clone()),
            kind: command.kind.into(),
            resource_parent: MessageField::some(command.resource_parent.clone()),
        });
        Ok(Decision::event(event))
    }
}
