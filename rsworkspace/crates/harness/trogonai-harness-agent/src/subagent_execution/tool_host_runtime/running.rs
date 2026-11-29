//! The children of one root that are running a turn right now.
//!
//! Counted in memory rather than read from the durable registries, on purpose.
//! Every host drives a child's turn inside the tool call that started it, so
//! what is running is exactly what some live call is driving, and a count that
//! lives with those calls cannot outlast them. A count read back from disk
//! could: a process that stopped mid-turn leaves a child marked running until
//! recovery reaches it, and a cap reading that would refuse work for a child
//! nothing is running.

use std::cell::{Cell, RefCell};

use trogonai_harness_config::MaxRunningSubagents;
use trogonai_harness_types::SessionId;

/// One running turn's place, held for as long as some call is driving it.
#[derive(Debug)]
struct Entry {
    token: u64,
    child: Option<SessionId>,
}

/// Which children of one root are running a turn, under the root's cap.
#[derive(Debug)]
pub struct RunningChildren {
    limit: MaxRunningSubagents,
    entries: RefCell<Vec<Entry>>,
    next_token: Cell<u64>,
}

impl RunningChildren {
    /// Nothing running yet, under `limit`.
    #[must_use]
    pub const fn new(limit: MaxRunningSubagents) -> Self {
        Self {
            limit,
            entries: RefCell::new(Vec::new()),
            next_token: Cell::new(0),
        }
    }

    /// How many turns are running.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn count(&self) -> usize {
        self.entries.borrow().len()
    }

    /// Whether `child` is one of the children running a turn.
    #[must_use]
    pub fn is_running(&self, child: &SessionId) -> bool {
        self.entries
            .borrow()
            .iter()
            .any(|entry| entry.child.as_ref() == Some(child))
    }

    /// Takes a place for one more running turn, or `None` at the cap.
    ///
    /// The place is given back when the permit drops, so a turn that finishes,
    /// fails, is cancelled, or whose call is abandoned frees it all the same.
    #[must_use]
    pub fn try_admit(&self) -> Option<RunningChildPermit<'_>> {
        let mut entries = self.entries.borrow_mut();
        if !self.limit.admits_another(entries.len()) {
            return None;
        }
        let token = self.next_token.get();
        self.next_token.set(token.wrapping_add(1));
        entries.push(Entry { token, child: None });
        Some(RunningChildPermit { running: self, token })
    }
}

/// A place among a root's running children, released on drop.
#[derive(Debug)]
pub struct RunningChildPermit<'a> {
    running: &'a RunningChildren,
    token: u64,
}

impl RunningChildPermit<'_> {
    /// Names the child whose turn holds this place, once admission has chosen it.
    pub fn bind(&self, child: SessionId) {
        if let Some(entry) = self
            .running
            .entries
            .borrow_mut()
            .iter_mut()
            .find(|entry| entry.token == self.token)
        {
            entry.child = Some(child);
        }
    }
}

impl Drop for RunningChildPermit<'_> {
    fn drop(&mut self) {
        self.running
            .entries
            .borrow_mut()
            .retain(|entry| entry.token != self.token);
    }
}

#[cfg(test)]
mod tests;
