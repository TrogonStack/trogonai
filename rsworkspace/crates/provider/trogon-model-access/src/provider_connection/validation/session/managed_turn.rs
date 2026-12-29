//! Bind managed turn write authority to sealed primary completion evidence.
//!
//! [`trogon_session_plan::ManagedTurnOwners`] stays in session-plan. Model Access
//! supplies the journal-backed [`SealedTurnOutcomeEvidence`] implementation and
//! the drive_turn identity composition used to build exact pins.

use std::sync::Arc;

use buffa::Message as _;
use trogon_decider_runtime::CommandId;
use trogon_identity_types::SubjectPrincipal;
use trogon_session_plan::{
    ManagedTurnOwners, ManagedTurnPinParts, ManagedTurnPins, PlanError, PlanOwners, SealedTurnOutcomeEvidence,
    wire::session,
};
use trogon_session_store::SessionKey;
use uuid::Uuid;

use super::{ApprovalLease, ApprovedTurn, PrimaryCompletionJournal, RetainedPrimaryCompletionSeal, TenantAccount};
use crate::provider_connection::settings_rpc::Caller;

/// Deterministic turn and message IDs for one approved Session turn request.
///
/// Matches [`super::execute`] drive_turn derivation. The prompt and attempt are
/// deliberately absent so editing a retry cannot manufacture a fresh paid id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PrimaryTurnIds {
    pub turn: String,
    pub user: Uuid,
    pub assistant: Uuid,
}

impl PrimaryTurnIds {
    pub fn derive(request_id: Uuid, actor: &Caller, key: &SessionKey) -> Self {
        let scope = format!(
            "trogonai.session.primary-turn.v1\0{}\0{}\0{}",
            actor.tenant, actor.person, key
        );
        let turn = CommandId::derive(&request_id, scope.as_bytes());
        Self {
            turn: turn.to_string(),
            user: CommandId::derive(&turn.as_uuid(), b"user").as_uuid(),
            assistant: CommandId::derive(&turn.as_uuid(), b"assistant").as_uuid(),
        }
    }
}

/// Construction inputs for [`managed_turn_pins`] from one drive_turn request.
#[derive(Clone)]
pub struct ManagedTurnDriveParts<'a> {
    pub actor: &'a Caller,
    pub outcome_writer: SubjectPrincipal,
    pub key: SessionKey,
    pub plan_digest: [u8; 32],
    pub execution_attempt_id: &'a str,
    /// SHA-256 of authenticated `ExecutionAttemptStarted` original bytes.
    pub started_digest: [u8; 32],
    pub request_id: Uuid,
    pub prompt_text: &'a str,
}

/// Build exact [`ManagedTurnPins`] for the drive_turn IDs, approved prompt,
/// Session, authenticated actor and distinct outcome writer.
///
/// `started_digest` must come from authenticated Session evidence, never from
/// caller-proposed Started bytes.
pub fn managed_turn_pins(parts: ManagedTurnDriveParts<'_>) -> Result<ManagedTurnPins, PlanError> {
    if parts.request_id.is_nil()
        || parts.prompt_text.trim().is_empty()
        || parts.prompt_text.len() > crate::provider_connection::constants::MAX_TURN_PROMPT_BYTES
    {
        return Err(PlanError::InvalidPlan);
    }
    let ids = PrimaryTurnIds::derive(parts.request_id, parts.actor, &parts.key);
    ManagedTurnPins::new(ManagedTurnPinParts {
        caller: parts.actor.person.clone(),
        outcome_writer: parts.outcome_writer,
        key: parts.key,
        plan_digest: parts.plan_digest,
        execution_attempt_id: parts.execution_attempt_id.to_owned(),
        started_digest: parts.started_digest,
        turn_id: ids.turn,
        user_message_id: ids.user.to_string(),
        assistant_message_id: ids.assistant.to_string(),
        prompt_text_digest: ManagedTurnPins::digest_prompt_text(parts.prompt_text),
    })
}

/// Journal-backed sealed completion evidence for one retained primary grant.
///
/// Caller-supplied Complete bytes are never proof. Only an exact match against
/// [`PrimaryCompletionJournal::read`] for the grant's completion scope attests
/// the outcome.
pub(super) struct SealedPrimaryCompletionEvidence {
    journal: Arc<PrimaryCompletionJournal>,
    seal: RetainedPrimaryCompletionSeal,
}

impl SealedPrimaryCompletionEvidence {
    /// Bind the tenant journal to retained grant sealing materials.
    pub fn bind(journal: Arc<PrimaryCompletionJournal>, seal: RetainedPrimaryCompletionSeal) -> Self {
        Self { journal, seal }
    }

    /// Refuse pins that widen the retained reader, Session, plan or attempt.
    pub fn require_compatible(&self, pins: &ManagedTurnPins) -> Result<(), PlanError> {
        if !self.journal.belongs_to(self.seal.tenant()) || pins.caller() != self.seal.reader() {
            return Err(PlanError::SourceUnavailable);
        }
        if pins.key() != self.seal.key()
            || pins.plan_digest() != self.seal.plan_digest()
            || pins.execution_attempt_id() != self.seal.attempt()
        {
            return Err(PlanError::OriginalSourceMismatch);
        }
        Ok(())
    }
}

impl SealedTurnOutcomeEvidence for SealedPrimaryCompletionEvidence {
    async fn verify_complete(
        &self,
        pins: &ManagedTurnPins,
        start: &session::AssistantMessageStarted,
        original: &[u8],
    ) -> Result<(), PlanError> {
        self.require_compatible(pins)?;
        if start.session_id != pins.key().session_id()
            || start.turn_id != pins.turn_id()
            || start.message_id != pins.assistant_message_id()
            || start.model != self.seal.model_name()
            || start.settings.is_set()
        {
            return Err(PlanError::OriginalSourceMismatch);
        }
        let invocation = Uuid::parse_str(pins.assistant_message_id()).map_err(|_| PlanError::InvalidPlan)?;
        if invocation.is_nil() {
            return Err(PlanError::InvalidPlan);
        }
        let scope = self.seal.completion_scope(
            invocation,
            pins.prompt_text_digest(),
            pins.outcome_writer(),
            pins.turn_id(),
        );
        // Caller-supplied bytes are never proof. Compare against the sealed
        // journal first; only then inspect the authenticated original.
        let sealed = self
            .journal
            .read(&scope)
            .await
            .map_err(|_| PlanError::SourceUnavailable)?
            .ok_or(PlanError::SourceUnavailable)?;
        if sealed.as_slice() != original {
            return Err(PlanError::OriginalSourceMismatch);
        }
        let complete =
            session::CompleteAssistantMessage::decode_from_slice(sealed.as_slice()).map_err(|_| PlanError::Wire)?;
        if complete.session_id != pins.key().session_id()
            || complete.turn_id != pins.turn_id()
            || complete.message.message_id != pins.assistant_message_id()
            || complete.message.model.as_deref() != Some(self.seal.model_name())
        {
            return Err(PlanError::OriginalSourceMismatch);
        }
        Ok(())
    }
}

/// Consume an independent [`ApprovedTurn`], retain the completion seal, and bind
/// write owners for the exact pins. The turn lease is retained through source
/// grants and never treated as journal proof.
pub(super) fn compose_managed_turn_owners<O>(
    owners: Arc<O>,
    approval: ApprovedTurn,
    tenant: &TenantAccount,
    pins: ManagedTurnPins,
    journal: Arc<PrimaryCompletionJournal>,
    seal: RetainedPrimaryCompletionSeal,
) -> Result<ManagedTurnOwners<O, ApprovalLease, SealedPrimaryCompletionEvidence>, PlanError>
where
    O: PlanOwners,
{
    if seal.tenant() != tenant {
        return Err(PlanError::SourceUnavailable);
    }
    let lease = approval.into_authorized(tenant, &pins).map_err(|error| match error {
        super::GrantError::Expired | super::GrantError::Revoked => PlanError::AuthorityWithdrawn,
        _ => PlanError::SourceUnavailable,
    })?;
    let evidence = Arc::new(SealedPrimaryCompletionEvidence::bind(journal, seal));
    evidence.require_compatible(&pins)?;
    ManagedTurnOwners::new(owners, lease, pins, evidence)
}
