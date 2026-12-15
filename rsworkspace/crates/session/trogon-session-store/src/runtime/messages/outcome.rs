use std::collections::{BTreeMap, BTreeSet};

use trogon_decider_runtime::EventId;

use super::*;
use crate::{AssistantOutcomeAdmission, AssistantOutcomeAuthority, AssistantOutcomeCommand};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssistantOutcome {
    Completed,
    Failed,
}

#[derive(Default)]
pub(crate) struct Outcomes {
    pub first: BTreeMap<String, (AssistantOutcome, usize)>,
    pub anomalies: BTreeSet<String>,
    pub blocked_turns: BTreeSet<String>,
}

/// The original bytes remain in the sealed history. Only identity and status
/// are needed for the single-text projection.
pub(crate) struct OutcomeFact {
    outcome: AssistantOutcome,
    message_id: String,
    pub(crate) turn_id: String,
    model: Option<String>,
}

impl OutcomeFact {
    pub fn decode(wire: &Wire, key: &SessionKey, kind: &str, original: &[u8]) -> Result<Self, SessionError> {
        let fact = match kind {
            wire::AssistantMessageCompleted::FULL_NAME => {
                let value: wire::AssistantMessageCompleted = wire.decode(original)?;
                let message = value.message.as_option().ok_or(SessionError::MalformedWire)?;
                if value.session_id != key.session_id()
                    || message.role.as_known() != Some(wire::MessageRole::Assistant)
                    || message.model.as_deref().is_none_or(str::is_empty)
                    || single_text(message).is_none()
                    || value.finish_reason.as_known() != Some(wire::FinishReason::EndTurn)
                    || value.matched_stop_sequence.is_some()
                {
                    return Err(SessionError::MalformedWire);
                }
                Self {
                    outcome: AssistantOutcome::Completed,
                    message_id: message.message_id.clone(),
                    turn_id: value.turn_id,
                    model: message.model.clone(),
                }
            }
            wire::AssistantMessageFailed::FULL_NAME => {
                let value: wire::AssistantMessageFailed = wire.decode(original)?;
                if value.session_id != key.session_id()
                    || value
                        .reason
                        .as_known()
                        .is_none_or(|reason| reason == wire::AssistantMessageFailureReason::Unspecified)
                    || value.detail.is_some()
                {
                    return Err(SessionError::MalformedWire);
                }
                Self {
                    outcome: AssistantOutcome::Failed,
                    message_id: value.message_id,
                    turn_id: value.turn_id,
                    model: None,
                }
            }
            _ => return Err(SessionError::MalformedWire),
        };
        if !history::valid_id(&fact.message_id) || !history::valid_id(&fact.turn_id) {
            return Err(SessionError::MalformedWire);
        }
        Ok(fact)
    }

    fn id(&self, key: &SessionKey, attempt: &str) -> Option<CommandId> {
        match self.outcome {
            AssistantOutcome::Completed => command_id::<wire::CompleteAssistantMessage>(key, attempt, &self.message_id),
            AssistantOutcome::Failed => command_id::<wire::FailAssistantMessage>(key, attempt, &self.message_id),
        }
    }

    fn matches(&self, start: &wire::AssistantMessageStarted) -> bool {
        start.message_id == self.message_id
            && start.turn_id == self.turn_id
            && self.model.as_ref().is_none_or(|model| model == &start.model)
    }

    fn start<'a>(&self, history: &'a History) -> Result<&'a wire::AssistantMessageStarted, SessionError> {
        let mut starts = history
            .assistant_starts
            .iter()
            .filter(|start| start.turn_id == self.turn_id);
        let start = starts
            .next()
            .filter(|start| self.matches(start))
            .ok_or(SessionError::AssistantMessageConflict)?;
        if starts.next().is_some() || history.unbound_turns.contains(&self.turn_id) {
            return Err(SessionError::AssistantMessageConflict);
        }
        Ok(start)
    }

    fn recorded(&self, history: &History, id: CommandId, original: &[u8]) -> Result<bool, SessionError> {
        self.start(history)?;
        let Some((_, index)) = history.outcomes.first.get(&self.message_id) else {
            if history.outcomes.anomalies.contains(&self.message_id) {
                return Err(SessionError::AssistantMessageConflict);
            }
            return Ok(false);
        };
        let (event, bytes, _) = &history.originals[*index];
        if event.id != id.event_id(0) || bytes.as_slice() != original {
            return Err(SessionError::AssistantMessageConflict);
        }
        Ok(true)
    }
}

impl Outcomes {
    /// Fold in stream order. A late, orphaned or inconsistent fact remains
    /// visible for audit and can never replace the first joined result.
    pub fn observe(
        &mut self,
        fact: OutcomeFact,
        key: &SessionKey,
        attempt: Option<&str>,
        starts: &[wire::AssistantMessageStarted],
        event: EventId,
        index: usize,
    ) {
        let start = starts.iter().find(|start| start.message_id == fact.message_id);
        let bound = attempt
            .and_then(|attempt| fact.id(key, attempt))
            .is_some_and(|id| id.event_id(0) == event);
        if let Some(start) = start {
            self.blocked_turns.insert(start.turn_id.clone());
        }
        if !bound || !start.is_some_and(|start| fact.matches(start)) || self.first.contains_key(&fact.message_id) {
            self.anomalies.insert(fact.message_id);
        } else {
            self.first.insert(fact.message_id, (fact.outcome, index));
        }
    }
}

impl<S, A, C> SessionRuntime<S, A, C>
where
    S: StreamRead<SessionKey> + StreamAppend<SessionKey>,
    A: AssistantOutcomeAuthority<PlanIdentity: Sync>,
    C: SessionFactCodec,
{
    /// Persist an observed terminal result for one admitted generation. A
    /// caller uncertain about delivery must reconcile the original command.
    pub async fn record_assistant_outcome(
        &self,
        caller: &SubjectPrincipal,
        key: &SessionKey,
        execution_attempt_id: &str,
        plan_digest: &wire::Digest,
        command: AssistantOutcomeCommand<'_>,
    ) -> Result<StreamPosition, SessionError> {
        let wire = Wire::new()?;
        let (event_type, original_command) = match command {
            AssistantOutcomeCommand::Complete(bytes) => {
                let _: wire::CompleteAssistantMessage = wire.decode(bytes)?;
                (wire::AssistantMessageCompleted::FULL_NAME, bytes)
            }
            AssistantOutcomeCommand::Fail(bytes) => {
                let _: wire::FailAssistantMessage = wire.decode(bytes)?;
                (wire::AssistantMessageFailed::FULL_NAME, bytes)
            }
        };
        let fact = OutcomeFact::decode(&wire, key, event_type, original_command)?;
        if !history::valid_id(execution_attempt_id) {
            return Err(SessionError::MalformedWire);
        }
        let id = fact.id(key, execution_attempt_id).ok_or(SessionError::MalformedWire)?;
        let ready = self
            .read_ready_attempt(caller, key, execution_attempt_id, plan_digest)
            .await?
            .ok_or(SessionError::SourceChanged)?;
        let (identity, plan) = self.admit_ready_plan(caller, key, &ready).await?;
        let material = AssistantOutcomeAdmission {
            caller,
            key,
            identity: &identity,
            command,
            start: fact.start(&ready.history)?,
            attempt: ready.history.attempt_source().ok_or(SessionError::SourceChanged)?,
        };
        let writer = guarded(&[&ready.source, &plan], ready.deadline, async {
            self.admission
                .authorize_assistant_outcome(material)
                .await
                .map_err(|error| SessionError::Admission(Box::new(error)))
        })
        .await?;
        self.record_message(
            MessageWrite {
                key,
                execution_attempt_id,
                plan_digest,
                wire,
                id,
                original_command,
                event_type,
            },
            &ready,
            &plan,
            &writer,
            |history| fact.recorded(history, id, original_command),
        )
        .await
    }
}
