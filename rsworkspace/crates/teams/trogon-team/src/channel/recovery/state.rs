use std::collections::{BTreeMap, BTreeSet};

use trogon_decider::Evolve;

use super::super::ChannelError;
use super::super::constants::{CHANNEL_HISTORY_LIMIT, CHANNEL_RECOVERY_LIMIT};
use super::super::domain::{ChannelPrincipal, ChannelScope};
use super::events::ChannelRecoveryEvent;

/// Folded recovery stream for a frozen legacy channel.
///
/// Logical revision is [`CHANNEL_HISTORY_LIMIT`] plus the number of accepted recovery events.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChannelRecoveryState {
    scope: Option<ChannelScope>,
    event_count: u64,
    archived: bool,
    successor_channel_id: Option<String>,
    left: BTreeSet<ChannelPrincipal>,
    advanced: BTreeMap<ChannelPrincipal, u64>,
}

impl ChannelRecoveryState {
    /// Logical channel revision after applying this recovery history onto a frozen base.
    pub fn revision(&self) -> u64 {
        CHANNEL_HISTORY_LIMIT.get().saturating_add(self.event_count)
    }

    pub(in crate::channel) fn scope(&self) -> Option<&ChannelScope> {
        self.scope.as_ref()
    }

    pub(in crate::channel) fn archived(&self) -> bool {
        self.archived
    }

    pub(in crate::channel) fn successor_channel_id(&self) -> Option<&str> {
        self.successor_channel_id.as_deref()
    }

    pub(in crate::channel) fn left(&self) -> &BTreeSet<ChannelPrincipal> {
        &self.left
    }

    pub(in crate::channel) fn advanced(&self) -> &BTreeMap<ChannelPrincipal, u64> {
        &self.advanced
    }

    fn require_next(&self, scope: &ChannelScope, revision: u64) -> Result<(), ChannelError> {
        if revision > CHANNEL_HISTORY_LIMIT.get() + CHANNEL_RECOVERY_LIMIT.get() {
            return Err(ChannelError::HistoryLimit);
        }
        let next = self.revision().checked_add(1).ok_or(ChannelError::InvalidRevision)?;
        if revision != next {
            return Err(ChannelError::InvalidRevision);
        }
        match &self.scope {
            None => {
                scope.validate()?;
            }
            Some(existing) if existing != scope => return Err(ChannelError::WrongStream),
            Some(_) => {}
        }
        Ok(())
    }
}

impl Evolve<ChannelRecoveryEvent> for ChannelRecoveryState {
    type Error = ChannelError;

    fn evolve(mut self, event: &ChannelRecoveryEvent) -> Result<Self, ChannelError> {
        self.require_next(event.scope(), event.revision())?;
        match event {
            ChannelRecoveryEvent::Archived(_) | ChannelRecoveryEvent::Rotated(_) => {
                if self.archived {
                    return Err(ChannelError::Archived);
                }
                if let ChannelRecoveryEvent::Rotated(rotated) = event {
                    if rotated.successor_channel_id == rotated.scope.channel_id {
                        return Err(ChannelError::InvalidSuccessor);
                    }
                    self.successor_channel_id = Some(rotated.successor_channel_id.clone());
                }
                self.archived = true;
            }
            ChannelRecoveryEvent::Left(left) => {
                if !self.left.insert(left.principal.clone()) {
                    return Err(ChannelError::NotMember);
                }
            }
            ChannelRecoveryEvent::CursorAdvanced(advanced) => {
                if self.left.contains(&advanced.principal) {
                    return Err(ChannelError::NotMember);
                }
                if advanced.cursor == 0
                    || advanced.cursor > CHANNEL_HISTORY_LIMIT.get()
                    || self
                        .advanced
                        .insert(advanced.principal.clone(), advanced.cursor)
                        .is_some()
                {
                    return Err(ChannelError::InvalidCursor);
                }
            }
        }
        self.scope.get_or_insert_with(|| event.scope().clone());
        self.event_count += 1;
        Ok(self)
    }
}
