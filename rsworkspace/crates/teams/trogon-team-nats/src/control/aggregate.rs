use std::collections::HashMap;
use trogon_decider_runtime::Evolve;

use super::constants::REQUEST_REVIEW;
use super::event::ControlEvent;
use super::types::{ControlCommand, ControlDecision, ControlState};
use super::{ControlError, action};

/// Replay of one handoff's control history. Default is an untouched active handoff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ControlAggregate {
    pub revision: u64,
    pub status: String,
    pub approved_turn: Option<u32>,
    pub decisions: HashMap<String, ControlCommand>,
    /// Durable decisions in append order (oldest first).
    pub history: Vec<ControlDecision>,
}

impl Default for ControlAggregate {
    fn default() -> Self {
        Self {
            revision: 1,
            status: super::constants::ACTIVE.into(),
            approved_turn: None,
            decisions: HashMap::new(),
            history: Vec::new(),
        }
    }
}

impl ControlAggregate {
    pub(super) fn review_requester(&self) -> Option<&str> {
        self.history
            .last()
            .filter(|item| item.action == REQUEST_REVIEW)
            .map(|item| item.actor_id.as_str())
    }

    pub(crate) fn view(&self) -> ControlState {
        ControlState {
            revision: self.revision,
            status: self.status.clone(),
            approved_turn: self.approved_turn,
        }
    }
}

impl Evolve<ControlEvent> for ControlAggregate {
    type Error = ControlError;

    fn evolve(mut self, event: &ControlEvent) -> Result<Self, Self::Error> {
        let next = self.revision.checked_add(1).ok_or(ControlError::Invalid)?;
        if event.revision != next {
            return Err(ControlError::Invalid);
        }
        if action::next_status(&self.status, &event.action)? != event.status || event.at_unix_ms == 0 {
            return Err(ControlError::Invalid);
        }
        // Replay rejects a same-actor approval the same way decide refuses to write one.
        action::require_distinct_approver(&event.action, &event.actor, self.review_requester())
            .map_err(|_| ControlError::Invalid)?;
        if let Some(turn) = action::approval_turn(&event.action) {
            // Replay rejects non-increasing turn approvals the same way decide refuses them.
            action::require_turn_approval(self.approved_turn, turn).map_err(|_| ControlError::Invalid)?;
        }
        let command = ControlCommand {
            expected_revision: self.revision,
            request_id: event.request_id.clone(),
            actor: event.actor.clone(),
            action: event.action.clone(),
            reason: event.reason.clone(),
        };
        command.validate()?;
        if self.decisions.insert(event.request_id.clone(), command).is_some() {
            return Err(ControlError::Invalid);
        }
        self.history.push(ControlDecision {
            revision: event.revision,
            action: event.action.clone(),
            actor_id: event.actor.clone(),
            reason: event.reason.clone(),
            timestamp_ms: event.at_unix_ms,
        });
        self.revision = event.revision;
        self.status = event.status.clone();
        if let Some(turn) = action::approval_turn(&event.action) {
            self.approved_turn = Some(turn);
        }
        Ok(self)
    }
}
