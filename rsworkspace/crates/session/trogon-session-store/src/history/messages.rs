use std::collections::{BTreeMap, BTreeSet};

use buffa::MessageName;
use trogon_decider_runtime::{CommandId, EventId};

use super::{History, valid_id};
use crate::{SessionError, SessionKey, original::Wire, wire};

/// The issuing attempt and message UUID form the retry key. Session and
/// command type scope it across all subjects sharing the physical stream.
pub(crate) fn command_id<T: MessageName>(key: &SessionKey, attempt: &str, message: &str) -> Option<CommandId> {
    let id = message.parse::<CommandId>().ok()?;
    if id.as_uuid().is_nil() || id.to_string() != message {
        return None;
    }
    let scope = format!("{}\0{}\0{attempt}", key.subject(), T::FULL_NAME);
    Some(CommandId::derive(&id.as_uuid(), scope.as_bytes()))
}

/// The managed profile accepts a single text block with no additional
/// provider data. Replay and the write boundary use the same projection.
pub(crate) fn user_text(message: &wire::CanonicalMessage) -> Option<&str> {
    if message.role.as_known() != Some(wire::MessageRole::User) || message.model.is_some() || message.usage.is_set() {
        return None;
    }
    single_text(message)
}

fn single_text(message: &wire::CanonicalMessage) -> Option<&str> {
    let [block] = message.content.as_slice() else {
        return None;
    };
    let wire::content_block::Kind::Text(text) = block.kind.as_ref()? else {
        return None;
    };
    let timestamp = message.created_at.as_option()?;
    ((-62_135_596_800..=253_402_300_799).contains(&timestamp.seconds)
        && (0..1_000_000_000).contains(&timestamp.nanos)
        && block.citations.is_empty()
        && !text.is_empty())
    .then_some(text)
}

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
        if !valid_id(&fact.message_id) || !valid_id(&fact.turn_id) {
            return Err(SessionError::MalformedWire);
        }
        Ok(fact)
    }

    pub(crate) fn id(&self, key: &SessionKey, attempt: &str) -> Option<CommandId> {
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

    pub(crate) fn start<'a>(&self, history: &'a History) -> Result<&'a wire::AssistantMessageStarted, SessionError> {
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

    pub(crate) fn recorded(&self, history: &History, id: CommandId, original: &[u8]) -> Result<bool, SessionError> {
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
