//! Following a command's descendants so none of them outlive it.
//!
//! Reading the machine is [`trogonai_harness_host::ProcessLineage`]. What is here is the
//! walking and the bookkeeping, which is all of the behaviour worth a test.

use trogonai_harness_host::{
    CompletionStanding, LineageError, ProcessEntry, ProcessGroupId, ProcessGroupState, ProcessId, ProcessIdentity,
    ProcessLineage, SessionId, Signal, SignalError,
};

/// One process this tree is following.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TrackedProcess {
    pid: ProcessId,
    identity: ProcessIdentity,
}

impl TrackedProcess {
    const fn is(self, entry: &ProcessEntry) -> bool {
        self.pid.get() == entry.pid.get() && identity_eq(self.identity, entry.identity)
    }
}

const fn identity_eq(left: ProcessIdentity, right: ProcessIdentity) -> bool {
    match (left, right) {
        (ProcessIdentity::StartedAt(a), ProcessIdentity::StartedAt(b))
        | (ProcessIdentity::UniqueId(a), ProcessIdentity::UniqueId(b)) => a == b,
        _ => false,
    }
}

/// How much of a tree a signal reached.
///
/// The count alone cannot tell a caller it is done: a tree of four where three
/// had already exited and one refused the signal counts the same as a tree of
/// four where three exited and one was skipped on purpose. `incomplete` is the
/// difference, and it is what a caller waiting for a tree to go quiet reads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeliverySummary {
    /// How many processes took the signal.
    pub delivered: usize,
    /// Whether anything that should have taken it could not be reached.
    pub incomplete: bool,
}

/// How much of a tree a signal reached after its command finished on its own.
///
/// `kept_detached` counts the daemons the latest pass left running, because they moved to a
/// session of their own.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CompletionDelivery {
    /// What the processes still in the command's session made of the signal.
    pub delivery: DeliverySummary,
    /// How many processes were left running as detached daemons.
    pub kept_detached: usize,
}

/// A command's root process and everything it started.
///
/// Built empty, filled by [`Self::follow`], and read by [`Self::signal`] and
/// [`Self::any_alive`]. Nothing here reaches the machine on its own: every
/// method that needs to see it is handed the lineage to ask.
#[derive(Debug, Clone, Default)]
pub struct ProcessTree {
    root: Option<TrackedProcess>,
    processes: Vec<TrackedProcess>,
}

impl ProcessTree {
    /// A tree following nothing yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            root: None,
            processes: Vec::new(),
        }
    }

    /// How many processes are being followed, the root included.
    #[must_use]
    pub fn len(&self) -> usize {
        self.processes.len() + usize::from(self.root.is_some())
    }

    /// Whether nothing is being followed.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.root.is_none() && self.processes.is_empty()
    }

    /// Takes `root_pid` as the root and walks down to everything under it.
    ///
    /// Called again as the run goes on. A process that started after the last
    /// walk joins the tree; one that exited stays in it, because its identity
    /// is what stops it being confused with whoever takes its number next, and
    /// forgetting it would not make the tree smaller for long.
    ///
    /// # Errors
    ///
    /// [`LineageError`] when the running processes cannot be read at all.
    pub async fn follow(&mut self, lineage: &dyn ProcessLineage, root_pid: ProcessId) -> Result<(), LineageError> {
        let table = lineage.table().await?;
        let root_entry = find(&table, root_pid);

        if let Some(entry) = root_entry {
            match self.root {
                None => self.root = Some(tracked(entry)),
                Some(root) if !root.is(entry) => return Ok(()),
                Some(_) => {}
            }
        }

        if let Some(root) = self.root
            && root_entry.is_some_and(|entry| root.is(entry))
        {
            self.descend_from(root, &table);
        } else {
            self.follow_orphans(&table);
        }

        let mut index = 0;
        while index < self.processes.len() {
            let parent = self.processes[index];
            index += 1;
            if find(&table, parent.pid).is_some_and(|entry| parent.is(entry)) {
                self.descend_from(parent, &table);
            }
        }
        Ok(())
    }

    /// Takes `root_pid` as a second root without disturbing the first.
    ///
    /// A run that is given a process group of its own still has the process
    /// that launched it above, and a sandbox tearing the run down wants both
    /// halves. Unlike [`Self::follow`] this never becomes the root: a tree has
    /// one, and it is the one the run started with.
    ///
    /// # Errors
    ///
    /// [`LineageError`] when the running processes cannot be read at all.
    pub async fn follow_also(&mut self, lineage: &dyn ProcessLineage, root_pid: ProcessId) -> Result<(), LineageError> {
        let table = lineage.table().await?;
        let Some(entry) = find(&table, root_pid) else {
            return Ok(());
        };
        self.descend_from(tracked(entry), &table);
        Ok(())
    }

    /// Adds every process whose parent this tree already follows.
    ///
    /// The walk in [`Self::follow`] goes down from a process that is still
    /// there. This one goes the other way, over everything running, and is what
    /// finds a grandchild whose own parent exited and handed it upward: the
    /// link from that grandchild to the run is [`ProcessEntry::parent_identity`],
    /// which outlives the parent where a host can report it.
    ///
    /// Repeated until it stops finding anything, because a chain of orphans is
    /// only walkable one link per pass.
    ///
    /// # Errors
    ///
    /// [`LineageError`] when the running processes cannot be read at all.
    pub async fn follow_orphaned(&mut self, lineage: &dyn ProcessLineage) -> Result<(), LineageError> {
        let table = lineage.table().await?;
        self.follow_orphans(&table);
        Ok(())
    }

    fn follow_orphans(&mut self, table: &[ProcessEntry]) {
        let mut changed = true;
        while changed {
            changed = false;
            for entry in table {
                let Some(parent_identity) = entry.parent_identity else {
                    continue;
                };
                if !self.follows_identity(parent_identity) {
                    continue;
                }
                if self.admit(entry) {
                    changed = true;
                }
            }
        }
    }

    fn descend_from(&mut self, parent: TrackedProcess, table: &[ProcessEntry]) {
        for entry in table {
            if entry.parent.is_some_and(|pid| pid == parent.pid) {
                self.admit(entry);
            }
        }
    }

    fn admit(&mut self, entry: &ProcessEntry) -> bool {
        if self.root.is_some_and(|root| root.is(entry)) {
            return false;
        }
        for process in &mut self.processes {
            if process.pid != entry.pid {
                continue;
            }
            if identity_eq(process.identity, entry.identity) {
                return false;
            }
            process.identity = entry.identity;
            return true;
        }
        self.processes.push(tracked(entry));
        true
    }

    fn follows_identity(&self, identity: ProcessIdentity) -> bool {
        self.root.is_some_and(|root| identity_eq(root.identity, identity))
            || self
                .processes
                .iter()
                .any(|process| identity_eq(process.identity, identity))
    }

    /// Sends `signal` to everything being followed that is still itself.
    ///
    /// Descendants first and the root last, so a parent is not left waiting on
    /// a child it can no longer reach.
    ///
    /// A [`Signal::Kill`] is preceded by a [`Signal::Stop`] pass over the same
    /// processes, root first and then in the order they were found. A parent
    /// that outlives its child by even a moment runs its next command, as
    /// `sleep 30; rm -rf out` does once `sleep` is gone, and a shell with job
    /// control moves on when its foreground job stops as well, so parents are
    /// stopped before their children.
    ///
    /// `preserved_group` names a process group to leave alone. A run whose own
    /// group was given a grace period to shut down cleanly passes it here, and
    /// what gets signalled is what escaped that group. Passing [`None`] signals
    /// everything, and a process whose group cannot be read is skipped rather
    /// than signalled, because it might be in the group being spared.
    ///
    /// A process that has already exited, or whose number now belongs to
    /// somebody else, is neither signalled nor counted against the caller.
    pub async fn signal(
        &self,
        lineage: &dyn ProcessLineage,
        signal: Signal,
        preserved_group: Option<ProcessGroupId>,
    ) -> DeliverySummary {
        if signal == Signal::Kill {
            let _ = self
                .signal_once(lineage, Signal::Stop, preserved_group, Order::ParentsFirst)
                .await;
        }
        self.signal_once(lineage, signal, preserved_group, Order::ChildrenFirst)
            .await
    }

    async fn signal_once(
        &self,
        lineage: &dyn ProcessLineage,
        signal: Signal,
        preserved_group: Option<ProcessGroupId>,
        order: Order,
    ) -> DeliverySummary {
        let mut summary = DeliverySummary::default();
        let Ok(table) = lineage.table().await else {
            summary.incomplete = true;
            return summary;
        };
        for process in self.in_order(order) {
            self.deliver(process, lineage, signal, preserved_group, &table, &mut summary)
                .await;
        }
        summary
    }

    fn in_order(&self, order: Order) -> Vec<TrackedProcess> {
        match order {
            Order::ParentsFirst => self.root.iter().chain(self.processes.iter()).copied().collect(),
            Order::ChildrenFirst => self.processes.iter().rev().chain(self.root.iter()).copied().collect(),
        }
    }

    async fn deliver(
        &self,
        process: TrackedProcess,
        lineage: &dyn ProcessLineage,
        signal: Signal,
        preserved_group: Option<ProcessGroupId>,
        table: &[ProcessEntry],
        summary: &mut DeliverySummary,
    ) {
        let Some(entry) = find(table, process.pid) else {
            return;
        };
        if !process.is(entry) {
            return;
        }
        let group = match lineage.process_group(process.pid).await {
            ProcessGroupState::Found(group) => group,
            ProcessGroupState::Vanished => return,
            ProcessGroupState::Unavailable => {
                summary.incomplete = true;
                return;
            }
        };
        if !should_signal(Some(group), preserved_group) {
            return;
        }
        match lineage.signal(process.pid, signal).await {
            Ok(()) => summary.delivered += 1,
            Err(SignalError::Vanished) => {}
            Err(SignalError::Refused(_)) => summary.incomplete = true,
        }
    }

    /// Sends `signal` to everything being followed that is still in
    /// `command_session`, and leaves what moved to a session of its own
    /// running.
    ///
    /// Only a command that finished on its own asks this: a background server a tool started is
    /// meant to outlive the call that started it. Cancellation, timeout and owner loss still
    /// use [`Self::signal`], which spares nothing.
    ///
    /// A [`Signal::Kill`] is preceded by a stop pass, for the reason
    /// [`Self::signal`] gives.
    pub async fn signal_attached(
        &self,
        lineage: &dyn ProcessLineage,
        signal: Signal,
        command_session: SessionId,
    ) -> CompletionDelivery {
        if signal == Signal::Kill {
            let _ = self
                .signal_attached_once(lineage, Signal::Stop, command_session, Order::ParentsFirst)
                .await;
        }
        self.signal_attached_once(lineage, signal, command_session, Order::ChildrenFirst)
            .await
    }

    async fn signal_attached_once(
        &self,
        lineage: &dyn ProcessLineage,
        signal: Signal,
        command_session: SessionId,
        order: Order,
    ) -> CompletionDelivery {
        let mut result = CompletionDelivery::default();
        let Ok(table) = lineage.table().await else {
            result.delivery.incomplete = true;
            return result;
        };
        for process in self.in_order(order) {
            match standing(process, lineage, command_session, &table).await {
                CompletionStanding::Attached => {
                    self.deliver(process, lineage, signal, None, &table, &mut result.delivery)
                        .await;
                }
                CompletionStanding::Detached => result.kept_detached += 1,
                CompletionStanding::Gone => {}
            }
        }
        result
    }

    /// Whether anything being followed is still running as itself inside
    /// `command_session`.
    ///
    /// A machine whose processes cannot be read answers yes, the same way an unreadable process
    /// stays attached there: a caller chasing a tree to quiet keeps chasing rather than
    /// declaring a tree it cannot see empty.
    pub async fn any_attached_alive(&self, lineage: &dyn ProcessLineage, command_session: SessionId) -> bool {
        let Ok(table) = lineage.table().await else {
            return !self.is_empty();
        };
        for process in self.root.iter().chain(self.processes.iter()) {
            if standing(*process, lineage, command_session, &table).await == CompletionStanding::Attached {
                return true;
            }
        }
        false
    }

    /// Whether anything being followed is still running as itself.
    pub async fn any_alive(&self, lineage: &dyn ProcessLineage) -> bool {
        let Ok(table) = lineage.table().await else {
            return false;
        };
        self.root
            .iter()
            .chain(self.processes.iter())
            .any(|process| find(&table, process.pid).is_some_and(|entry| process.is(entry)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Order {
    ParentsFirst,
    ChildrenFirst,
}

async fn standing(
    process: TrackedProcess,
    lineage: &dyn ProcessLineage,
    command_session: SessionId,
    table: &[ProcessEntry],
) -> CompletionStanding {
    if !find(table, process.pid).is_some_and(|entry| process.is(entry)) {
        return CompletionStanding::Gone;
    }
    CompletionStanding::of(command_session, lineage.session(process.pid).await)
}

const fn tracked(entry: &ProcessEntry) -> TrackedProcess {
    TrackedProcess {
        pid: entry.pid,
        identity: entry.identity,
    }
}

fn find(table: &[ProcessEntry], pid: ProcessId) -> Option<&ProcessEntry> {
    table.iter().find(|entry| entry.pid == pid)
}

const fn should_signal(process_group: Option<ProcessGroupId>, preserved_group: Option<ProcessGroupId>) -> bool {
    let Some(preserved) = preserved_group else {
        return true;
    };
    let Some(actual) = process_group else {
        return false;
    };
    actual.get() != preserved.get()
}

#[cfg(test)]
mod tests;
