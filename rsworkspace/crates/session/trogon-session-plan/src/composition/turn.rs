//! Production turn write authority for one authorized managed prompt and result.
//!
//! [`ReadyPlanOwners`] stays read-only. This wrapper narrows an independent
//! revocable grant to exact turn pins and never treats that grant as proof of
//! an observed assistant outcome.

use std::sync::Arc;

use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogon_identity_types::{PrincipalKind, SubjectPrincipal};
use trogon_session_store::{
    AssistantOutcomeAdmission, AssistantOutcomeCommand, AssistantStartAdmission, AttemptSource, SessionAdmissionLease,
    SessionKey, UserMessageAdmission,
};

use super::CombinedLease;
use crate::{
    ManagedAssistantWriter, ManagedOutcomeWriter, ManagedReadyPlanIdentity, ManagedUserMessageWriter, PlanError,
    PlanOwnerContext, PlanOwners, owner::DelegationOwnerContext, shape, wire::session,
};

/// Construction inputs for [`ManagedTurnPins`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedTurnPinParts {
    pub caller: SubjectPrincipal,
    pub outcome_writer: SubjectPrincipal,
    pub key: SessionKey,
    pub plan_digest: [u8; 32],
    pub execution_attempt_id: String,
    pub started_digest: [u8; 32],
    pub turn_id: String,
    pub user_message_id: String,
    pub assistant_message_id: String,
    pub prompt_text_digest: [u8; 32],
}

/// Immutable pins for one authorized managed turn.
///
/// Prompt authorization binds the canonical user text digest, not the raw
/// `RecordUserMessage` bytes, because `created_at` is generated at runtime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedTurnPins {
    caller: SubjectPrincipal,
    outcome_writer: SubjectPrincipal,
    key: SessionKey,
    plan_digest: [u8; 32],
    execution_attempt_id: String,
    started_digest: [u8; 32],
    turn_id: String,
    user_message_id: String,
    assistant_message_id: String,
    prompt_text_digest: [u8; 32],
}

impl ManagedTurnPins {
    /// Bind the exact reader, independent outcome writer, Session, plan, Ready
    /// attempt, turn and message identities for one managed prompt.
    pub fn new(parts: ManagedTurnPinParts) -> Result<Self, PlanError> {
        if parts.caller.kind() != PrincipalKind::Person || parts.outcome_writer.kind() != PrincipalKind::Service {
            return Err(PlanError::InvalidPlan);
        }
        valid_turn_id(&parts.execution_attempt_id)?;
        valid_turn_id(&parts.turn_id)?;
        valid_turn_id(&parts.user_message_id)?;
        valid_turn_id(&parts.assistant_message_id)?;
        if parts.user_message_id == parts.assistant_message_id
            || parts.turn_id == parts.user_message_id
            || parts.turn_id == parts.assistant_message_id
        {
            return Err(PlanError::InvalidPlan);
        }
        Ok(Self {
            caller: parts.caller,
            outcome_writer: parts.outcome_writer,
            key: parts.key,
            plan_digest: parts.plan_digest,
            execution_attempt_id: parts.execution_attempt_id,
            started_digest: parts.started_digest,
            turn_id: parts.turn_id,
            user_message_id: parts.user_message_id,
            assistant_message_id: parts.assistant_message_id,
            prompt_text_digest: parts.prompt_text_digest,
        })
    }

    pub fn caller(&self) -> &SubjectPrincipal {
        &self.caller
    }

    pub fn outcome_writer(&self) -> &SubjectPrincipal {
        &self.outcome_writer
    }

    pub fn key(&self) -> &SessionKey {
        &self.key
    }

    pub fn plan_digest(&self) -> &[u8; 32] {
        &self.plan_digest
    }

    pub fn execution_attempt_id(&self) -> &str {
        &self.execution_attempt_id
    }

    pub fn started_digest(&self) -> &[u8; 32] {
        &self.started_digest
    }

    pub fn turn_id(&self) -> &str {
        &self.turn_id
    }

    pub fn user_message_id(&self) -> &str {
        &self.user_message_id
    }

    pub fn assistant_message_id(&self) -> &str {
        &self.assistant_message_id
    }

    pub fn prompt_text_digest(&self) -> &[u8; 32] {
        &self.prompt_text_digest
    }

    /// SHA-256 of the exact UTF-8 text of one canonical user content block.
    pub fn digest_prompt_text(text: &str) -> [u8; 32] {
        Sha256::digest(text.as_bytes()).into()
    }

    /// SHA-256 of the authenticated `ExecutionAttemptStarted` original bytes.
    pub fn digest_started(original_started: &[u8]) -> [u8; 32] {
        Sha256::digest(original_started).into()
    }
}

/// Model Access supplies sealed completion-journal verification.
///
/// A live turn grant is never proof that a completion was observed. Only the
/// journal owner can attest that `original` is the sealed Complete command for
/// these pins and the authenticated assistant start.
pub trait SealedTurnOutcomeEvidence: Send + Sync {
    fn verify_complete(
        &self,
        pins: &ManagedTurnPins,
        start: &session::AssistantMessageStarted,
        original: &[u8],
    ) -> impl std::future::Future<Output = Result<(), PlanError>> + Send;
}

/// Narrow write authority for one pinned managed turn.
///
/// Source and plan reads still go through `O`, but returned source leases always
/// retain the turn grant. Delegation stays refused.
pub struct ManagedTurnOwners<O, L, E> {
    owners: Arc<O>,
    grant: L,
    pins: ManagedTurnPins,
    evidence: Arc<E>,
}

impl<O, L, E> Clone for ManagedTurnOwners<O, L, E>
where
    L: Clone,
{
    fn clone(&self) -> Self {
        Self {
            owners: Arc::clone(&self.owners),
            grant: self.grant.clone(),
            pins: self.pins.clone(),
            evidence: Arc::clone(&self.evidence),
        }
    }
}

impl<O, L, E> ManagedTurnOwners<O, L, E>
where
    O: PlanOwners,
    L: SessionAdmissionLease + Clone,
    E: SealedTurnOutcomeEvidence,
{
    /// Bind an independent live grant to exact turn pins and sealed evidence.
    pub fn new(owners: Arc<O>, grant: L, pins: ManagedTurnPins, evidence: Arc<E>) -> Result<Self, PlanError> {
        crate::source::live(&grant)?;
        Ok(Self {
            owners,
            grant,
            pins,
            evidence,
        })
    }

    pub fn pins(&self) -> &ManagedTurnPins {
        &self.pins
    }

    fn require_live_grant(&self) -> Result<(), PlanError> {
        crate::source::live(&self.grant)
    }

    fn require_session(&self, caller: &SubjectPrincipal, key: &SessionKey) -> Result<(), PlanError> {
        if key != &self.pins.key {
            return Err(PlanError::OriginalSourceMismatch);
        }
        if caller != &self.pins.caller && caller != &self.pins.outcome_writer {
            return Err(PlanError::SourceUnavailable);
        }
        self.require_live_grant()
    }

    fn require_reader(&self, caller: &SubjectPrincipal, key: &SessionKey) -> Result<(), PlanError> {
        self.require_session(caller, key)?;
        if caller != &self.pins.caller {
            return Err(PlanError::SourceUnavailable);
        }
        Ok(())
    }

    fn require_outcome_writer(&self, caller: &SubjectPrincipal, key: &SessionKey) -> Result<(), PlanError> {
        self.require_session(caller, key)?;
        if caller != &self.pins.outcome_writer {
            return Err(PlanError::SourceUnavailable);
        }
        Ok(())
    }

    fn require_ready_attempt(
        &self,
        identity: &ManagedReadyPlanIdentity,
        key: &SessionKey,
        attempt: &AttemptSource<'_>,
    ) -> Result<(), PlanError> {
        if identity.session_key() != key || key != &self.pins.key {
            return Err(PlanError::OriginalSourceMismatch);
        }
        if identity.plan_digest() != &self.pins.plan_digest {
            return Err(PlanError::OriginalSourceMismatch);
        }
        let started = attempt.started;
        let ready = attempt.ready.ok_or(PlanError::OriginalSourceMismatch)?;
        if started.session_id != key.session_id()
            || ready.session_id != key.session_id()
            || started.execution_attempt_id != self.pins.execution_attempt_id
            || ready.execution_attempt_id != self.pins.execution_attempt_id
            || ManagedTurnPins::digest_started(attempt.original_started) != self.pins.started_digest
        {
            return Err(PlanError::OriginalSourceMismatch);
        }
        Ok(())
    }

    async fn retain_source(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
    ) -> Result<CombinedLease<O::SourceLease, L>, PlanError> {
        self.require_session(caller, key)?;
        let source = self.owners.authorize_source(caller, key).await?;
        self.require_live_grant()?;
        crate::source::live(&source)?;
        Ok(CombinedLease::new(source, self.grant.clone()))
    }
}

impl<O, L, E> PlanOwners for ManagedTurnOwners<O, L, E>
where
    O: PlanOwners,
    L: SessionAdmissionLease + Clone,
    E: SealedTurnOutcomeEvidence,
{
    type SourceLease = CombinedLease<O::SourceLease, L>;
    type PlanLease = O::PlanLease;

    async fn authorize_source(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
    ) -> Result<Self::SourceLease, PlanError> {
        self.retain_source(caller, key).await
    }

    async fn admit_plan(&self, context: PlanOwnerContext<'_>) -> Result<Self::PlanLease, PlanError> {
        self.require_session(context.caller, context.key)?;
        if context.plan.digest() != &self.pins.plan_digest {
            return Err(PlanError::OriginalSourceMismatch);
        }
        let lease = self.owners.admit_plan(context).await?;
        self.require_live_grant()?;
        crate::source::live(&lease)?;
        Ok(lease)
    }

    async fn authorize_delegation(&self, _: DelegationOwnerContext<'_>) -> Result<Self::SourceLease, PlanError> {
        Err(PlanError::UnsupportedRuntime)
    }
}

impl<O, L, E> ManagedUserMessageWriter for ManagedTurnOwners<O, L, E>
where
    O: PlanOwners,
    L: SessionAdmissionLease + Clone,
    E: SealedTurnOutcomeEvidence,
{
    async fn authorize_prompt(
        &self,
        material: UserMessageAdmission<'_, ManagedReadyPlanIdentity>,
    ) -> Result<Self::SourceLease, PlanError> {
        self.require_reader(material.caller, material.key)?;
        self.require_ready_attempt(material.identity, material.key, &material.attempt)?;
        let command = material.command;
        let text = prompt_text(command)?;
        if command.session_id != material.key.session_id()
            || command.turn_id != self.pins.turn_id
            || command.message.message_id != self.pins.user_message_id
            || ManagedTurnPins::digest_prompt_text(text) != self.pins.prompt_text_digest
        {
            return Err(PlanError::OriginalSourceMismatch);
        }
        self.retain_source(material.caller, material.key).await
    }
}

impl<O, L, E> ManagedAssistantWriter for ManagedTurnOwners<O, L, E>
where
    O: PlanOwners,
    L: SessionAdmissionLease + Clone,
    E: SealedTurnOutcomeEvidence,
{
    async fn authorize_generation(
        &self,
        material: AssistantStartAdmission<'_, ManagedReadyPlanIdentity>,
    ) -> Result<Self::SourceLease, PlanError> {
        self.require_reader(material.caller, material.key)?;
        self.require_ready_attempt(material.identity, material.key, &material.attempt)?;
        let command = material.command;
        if command.session_id != material.key.session_id()
            || command.turn_id != self.pins.turn_id
            || command.message_id != self.pins.assistant_message_id
            || command.model != material.identity.primary_model_name()
            || command.settings.is_set()
        {
            return Err(PlanError::OriginalSourceMismatch);
        }
        self.retain_source(material.caller, material.key).await
    }
}

impl<O, L, E> ManagedOutcomeWriter for ManagedTurnOwners<O, L, E>
where
    O: PlanOwners,
    L: SessionAdmissionLease + Clone,
    E: SealedTurnOutcomeEvidence,
{
    async fn authorize_outcome(
        &self,
        material: AssistantOutcomeAdmission<'_, ManagedReadyPlanIdentity>,
    ) -> Result<Self::SourceLease, PlanError> {
        self.require_outcome_writer(material.caller, material.key)?;
        self.require_ready_attempt(material.identity, material.key, &material.attempt)?;
        let start = material.start;
        if start.session_id != material.key.session_id()
            || start.turn_id != self.pins.turn_id
            || start.message_id != self.pins.assistant_message_id
            || start.model != material.identity.primary_model_name()
            || start.settings.is_set()
        {
            return Err(PlanError::OriginalSourceMismatch);
        }
        match material.command {
            AssistantOutcomeCommand::Complete(original) => {
                let complete =
                    session::CompleteAssistantMessage::decode_from_slice(original).map_err(|_| PlanError::Wire)?;
                if complete.session_id != material.key.session_id()
                    || complete.turn_id != self.pins.turn_id
                    || complete.message.message_id != self.pins.assistant_message_id
                    || complete.message.model.as_deref() != Some(material.identity.primary_model_name())
                {
                    return Err(PlanError::OriginalSourceMismatch);
                }
                let lease = self.retain_source(material.caller, material.key).await?;
                tokio::select! {
                    biased;
                    () = lease.withdrawn() => return Err(PlanError::AuthorityWithdrawn),
                    result = self.evidence.verify_complete(&self.pins, start, original) => result?,
                }
                lease.require_live()?;
                Ok(lease)
            }
            AssistantOutcomeCommand::Fail(_) => {
                // Failures also need independent observation; this wrapper only
                // settles journal-backed completions for the gateway turn path.
                Err(PlanError::SourceUnavailable)
            }
        }
    }
}

fn valid_turn_id(value: &str) -> Result<(), PlanError> {
    shape::bounded(value, 128)?;
    if !value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(PlanError::InvalidPlan);
    }
    Ok(())
}

/// Mirror the Session store single-text user projection without hashing `created_at`.
fn prompt_text(command: &session::RecordUserMessage) -> Result<&str, PlanError> {
    let message = command.message.as_option().ok_or(PlanError::InvalidPlan)?;
    if message.role.as_known() != Some(session::MessageRole::User) || message.model.is_some() || message.usage.is_set()
    {
        return Err(PlanError::InvalidPlan);
    }
    let [block] = message.content.as_slice() else {
        return Err(PlanError::InvalidPlan);
    };
    let session::content_block::Kind::Text(text) = block.kind.as_ref().ok_or(PlanError::InvalidPlan)? else {
        return Err(PlanError::InvalidPlan);
    };
    let timestamp = message.created_at.as_option().ok_or(PlanError::InvalidPlan)?;
    if !(-62_135_596_800..=253_402_300_799).contains(&timestamp.seconds)
        || !(0..1_000_000_000).contains(&timestamp.nanos)
        || !block.citations.is_empty()
        || text.is_empty()
    {
        return Err(PlanError::InvalidPlan);
    }
    Ok(text)
}

#[cfg(test)]
mod tests;
