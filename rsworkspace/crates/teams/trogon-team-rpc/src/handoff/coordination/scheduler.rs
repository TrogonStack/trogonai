//! In-process fairness for pending private-role reconcile.
//!
//! Terminal Accepted/Expired keys may linger in the durable key listing. This
//! scheduler keeps a disposable, process-local hint so those keys do not
//! consume the per-tick work bound. Hints are learned only from an
//! authoritative `PendingRoleRequests::get`, never from snapshots, and are
//! discarded on restart. Selection rotates by stable key identity so inserts
//! and removals cannot starve remaining pending entries.

use std::collections::HashSet;

use trogon_team_nats::PendingRoleKey;

use super::super::constants::MESSAGE_LIMIT;

/// Process-local pending-role reconcile cursor and terminal-key hints.
#[derive(Default)]
pub(in crate::handoff) struct PendingRoleScheduler {
    /// Exclusive cursor: the next tick starts strictly after this key.
    after: Option<PendingRoleKey>,
    /// Keys whose last authoritative get returned Accepted or Expired.
    terminal: HashSet<PendingRoleKey>,
}

impl PendingRoleScheduler {
    /// Returns up to [`MESSAGE_LIMIT`] non-terminal keys, rotating after the
    /// stored cursor. Advances the cursor to the last selected key.
    ///
    /// `keys` must already be the authorized, sorted Project listing. Known
    /// terminal hints are skipped before the work bound is applied. Hints for
    /// keys that disappeared from the listing are dropped.
    pub(in crate::handoff) fn select(&mut self, keys: &[PendingRoleKey]) -> Vec<PendingRoleKey> {
        self.terminal.retain(|key| keys.binary_search(key).is_ok());
        let start = self
            .after
            .as_ref()
            .map_or(0, |cursor| keys.partition_point(|key| key <= cursor));
        let (before, after) = keys.split_at(start);
        let selected: Vec<_> = after
            .iter()
            .chain(before)
            .filter(|key| !self.terminal.contains(*key))
            .take(MESSAGE_LIMIT)
            .cloned()
            .collect();
        self.after = selected.last().cloned();
        selected
    }

    /// Records a key only after an authoritative get returned Accepted or Expired.
    pub(in crate::handoff) fn remember_terminal(&mut self, key: &PendingRoleKey) {
        self.terminal.insert(key.clone());
    }
}

#[cfg(test)]
mod tests;
