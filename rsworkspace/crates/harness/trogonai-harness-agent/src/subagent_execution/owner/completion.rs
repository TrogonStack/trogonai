//! What the owner remembers about children that have already finished.
//!
//! A child's run ends on the reaper's thread, and the caller who wants to know
//! how it went may not ask until later. The cache is what bridges that gap: the
//! last few outcomes are kept so a question that arrives after the slot is gone
//! still gets an answer, and the answer is consumed by whoever takes it so a
//! stale outcome cannot be read twice as if it were two runs.

use std::collections::VecDeque;

use trogonai_harness_subagent::execution::recovery::ChildResult;
use trogonai_harness_types::SessionId;

use super::Owner;

pub use crate::subagent_execution::owner::constants::COMPLETION_CAPACITY;

/// How one child's run ended, kept until somebody asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    /// The child whose run this describes.
    pub child_id: SessionId,
    /// What that run came to.
    pub result: ChildResult,
}

/// The last few finished children, newest last.
///
/// Bounded at [`COMPLETION_CAPACITY`].
#[derive(Debug, Clone, Default)]
pub struct CompletionCache {
    entries: VecDeque<Completion>,
}

impl CompletionCache {
    /// An empty cache.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
        }
    }

    /// Remembers how one child's run ended, evicting the oldest outcome when
    /// the cache is already full.
    pub fn cache(&mut self, child_id: SessionId, result: ChildResult) {
        if self.entries.len() == COMPLETION_CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back(Completion { child_id, result });
    }

    /// Takes one child's outcome, so the next caller to ask is told nothing.
    pub fn take(&mut self, child_id: &SessionId) -> Option<ChildResult> {
        let index = self
            .entries
            .iter()
            .position(|completion| completion.child_id == *child_id)?;
        self.entries.remove(index).map(|completion| completion.result)
    }

    /// Forgets one child's outcome without reading it.
    pub fn drop_for(&mut self, child_id: &SessionId) {
        let _ = self.take(child_id);
    }

    /// Reads one child's outcome without consuming it.
    #[must_use]
    pub fn get(&self, child_id: &SessionId) -> Option<ChildResult> {
        self.entries
            .iter()
            .find(|completion| completion.child_id == *child_id)
            .map(|completion| completion.result)
    }

    /// Every outcome remembered, oldest first.
    ///
    /// `get` answers "what is this child's outcome" and stops at the first entry for that
    /// child. A caller asking "is there an entry that is both for this child and of this kind"
    /// is asking a different question, and `Owner::external_busy` asks exactly that, so it
    /// scans instead. Mirrors `ExternalBusySet::iter`.
    pub fn iter(&self) -> impl Iterator<Item = (&SessionId, ChildResult)> {
        self.entries
            .iter()
            .map(|completion| (&completion.child_id, completion.result))
    }

    /// How many outcomes are remembered right now.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing is remembered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// What one pass of a child's queue came to.
///
/// Only [`Self::MoreWork`] is new, so it is the only variant here: the rest is the
/// [`ChildResult`] the pass already produced, and the hand-written mapping and its unreachable
/// arms have nothing left to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OneResult {
    /// The queue still holds something runnable, so the child goes round again.
    MoreWork,
    /// The pass ended the child's run, and this is what the run came to.
    Child(ChildResult),
}

impl Owner<'_> {
    /// Remembers how a child's run ended, for a caller who has not asked yet.
    ///
    /// There is no mutex here, and `&mut self` says what the suffix said, so it is gone, as it
    /// is on the waiter and notification families.
    pub(super) fn cache_completion(&mut self, child_id: SessionId, result: ChildResult) {
        self.completions.cache(child_id, result);
    }

    /// Takes how a child's run ended, so the next caller to ask is told
    /// nothing.
    pub(super) fn take_completion(&mut self, child_id: &SessionId) -> Option<ChildResult> {
        self.completions.take(child_id)
    }

    /// Forgets how a child's run ended without reading it.
    ///
    /// Called before a child's slot is reused or created, which is what keeps
    /// one child from ever holding two entries in the cache.
    pub(super) fn drop_completion(&mut self, child_id: &SessionId) {
        self.completions.drop_for(child_id);
    }

    /// The latest outcome this process has observed for a child, without
    /// consuming it.
    ///
    /// The child's durable lifecycle stays authoritative for everything else.
    /// This exists for the outcomes that cannot be committed to the control
    /// record at all, such as losing the session to another writer.
    #[must_use]
    pub fn last_result(&self, child_id: &SessionId) -> Option<ChildResult> {
        if let Some(slot) = self.find_slot(child_id)
            && slot.is_finished()
        {
            return Some(slot.result);
        }
        self.completions.get(child_id)
    }
}

#[cfg(test)]
mod tests;
