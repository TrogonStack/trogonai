//! Running terminal-attached commands over an owned pseudo-terminal.
//!
//! Direct spawning wires all child standard streams to duplicates of the pty slave and makes the
//! child a session leader with that slave as its controlling terminal. It has no
//! separate launcher/bootstrap boundary: successful spawn publishes [`TerminalLifecycle::Prepared`]
//! and [`TerminalLifecycle::ShellReady`] with the child pid, followed by
//! [`TerminalLifecycle::CommandStarted`] when [`TerminalLaunch::names_a_distinct_command`] applies.
//!
//! A reader drains the pty master while a supervisor waits for the child. The supervisor joins the
//! reader before publishing [`TerminalEvent::Ended`], so completion cannot overtake preceding
//! output.

use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_channel::mpsc::{Sender, channel};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fd::OwnedFd;
use rustix::io::{self, Errno};
use rustix::process::Signal;
use trogonai_harness_host::process::ExitStatus;
use trogonai_harness_host::process_lineage::{ProcessEntry, ProcessId};
use trogonai_harness_host::terminal_session::{
    TerminalEvent, TerminalEvents, TerminalHandle, TerminalLaunch, TerminalLifecycle, TerminalSessionError,
    TerminalSessions, TerminalSignal, TerminalSize,
};

use crate::bounded::{EVENT_BACKLOG, send_sleeping, send_waiting};
use crate::pty::{self, Pty, PtyOpenError};

mod constants;
use constants::{
    CLOSE_POLL_INTERVAL, DESCENDANT_EXIT_GRACE, NONBLOCKING_READ_RETRY, READ_CHUNK_BYTES, TRACKING_POLL_INTERVAL,
};

/// Opens terminal sessions by spawning the target command directly over a
/// pty this process owns.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeTerminalSessions;

impl NativeTerminalSessions {
    /// A terminal seam that reaches the platform directly.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl TerminalSessions for NativeTerminalSessions {
    async fn open(&self, launch: TerminalLaunch) -> Result<Box<dyn TerminalHandle>, TerminalSessionError> {
        let Pty { master, slave } = pty::open_pty_detailed().map_err(|error| match error {
            PtyOpenError::Unsupported => TerminalSessionError::Unsupported,
            PtyOpenError::Unavailable { .. } => TerminalSessionError::Refused(error.to_string()),
        })?;

        pty::resize_fd(&master, launch.size).map_err(|_| {
            TerminalSessionError::Refused("the terminal could not be sized before its command started".to_owned())
        })?;

        if launch.bootstrap.is_some() {
            // The bootstrap script is what turns echo back on once it has
            // readied the shell; until then, its own probing should not be
            // echoed back at whoever is watching the session.
            let _ = pty::set_echo(&slave, false);
        }

        let child_stdin = dup_refused(&slave)?;
        let child_stdout = dup_refused(&slave)?;
        let child_stderr = dup_refused(&slave)?;
        // Darwin can discard unread output when the last slave closes.
        // The reader retains this descriptor through its final command drain.

        let mut os = crate::process::program(&launch.command)
            .map_err(|error| TerminalSessionError::Refused(error.to_string()))?;
        os.stdin(Stdio::from(child_stdin));
        os.stdout(Stdio::from(child_stdout));
        os.stderr(Stdio::from(child_stderr));
        pty::lead_session_on_pty(&mut os);
        let child = crate::process::started(os, &launch.command)
            .map_err(|error| TerminalSessionError::Refused(error.to_string()))?;
        let pid = process_id(&child);

        if let Some(bootstrap) = &launch.bootstrap {
            let _ = pty::write_all_fd(&master, bootstrap, true);
        }

        let (mut sender, receiver) = channel(EVENT_BACKLOG);
        let _ = send_sleeping(&mut sender, Ok(TerminalEvent::Lifecycle(TerminalLifecycle::Prepared)));
        if let Some(pid) = pid {
            let _ = send_sleeping(
                &mut sender,
                Ok(TerminalEvent::Lifecycle(TerminalLifecycle::ShellReady(pid))),
            );
            if launch.names_a_distinct_command {
                let _ = send_sleeping(
                    &mut sender,
                    Ok(TerminalEvent::Lifecycle(TerminalLifecycle::CommandStarted(pid))),
                );
            }
        }

        let ended = Arc::new(AtomicBool::new(false));
        let child = Arc::new(Mutex::new(TerminalChild {
            child,
            status: None,
            descendants: TerminalDescendants::new(pid),
        }));
        #[cfg(test)]
        tests::observe_root_selector_child(&child);
        let reader_master = dup_refused(&master)?;
        let mut reader_sender = sender.clone();
        let reader_ended = Arc::clone(&ended);
        let reader_child = Arc::clone(&child);
        #[cfg(test)]
        let read_start_gate = tests::take_read_start_gate();
        let reader = thread::spawn(move || {
            #[cfg(test)]
            tests::wait_read_start_gate(read_start_gate);
            read_output(reader_master, slave, &mut reader_sender, &reader_ended, &reader_child);
        });

        #[cfg(test)]
        let observation_gate = tests::take_owner_observation_gate();
        #[cfg(test)]
        let supervisor_gate = observation_gate.clone();
        let supervisor_ended = Arc::clone(&ended);
        let supervisor_child = Arc::clone(&child);
        #[cfg(test)]
        let natural_cleanup_probe = natural_cleanup_test::take();
        thread::spawn(move || {
            #[cfg(test)]
            let _natural_cleanup = natural_cleanup_test::activate(natural_cleanup_probe);
            // Leave a short-lived child observable as a zombie long enough
            // for the queued `CommandStarted` event to capture its
            // process-instance token. Reaping immediately races that identity
            // check for commands such as `echo` that exit in one scheduler
            // turn.
            let observable_until = Instant::now() + Duration::from_millis(250);
            let status = loop {
                let snapshot = ObservedProcesses::capture();
                // Descendants holding the slave must retain the leader's PID
                // anchor even when the leader has already exited naturally.
                let status = {
                    let mut child = supervisor_child
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    #[cfg(test)]
                    if let Some(gate) = &supervisor_gate {
                        gate.wait_armed();
                    }
                    child.apply_supervisor_observation(&snapshot);
                    drop(snapshot);
                    if Instant::now() >= observable_until && reader.is_finished() {
                        child.poll()
                    } else {
                        None
                    }
                };
                if let Some(status) = status {
                    break status;
                }
                thread::sleep(CLOSE_POLL_INTERVAL);
            };
            supervisor_ended.store(true, Ordering::Release);
            let _ = reader.join();
            let _ = send_waiting(&mut sender, Ok(TerminalEvent::Ended(status)));
        });

        Ok(Box::new(NativeTerminalHandle {
            #[cfg(test)]
            observation_gate,
            master,
            pid,
            child,
            ended,
            input_closed: AtomicBool::new(false),
            events: Mutex::new(Some(Box::pin(receiver))),
        }))
    }
}

/// A terminal session opened by [`NativeTerminalSessions`].
pub struct NativeTerminalHandle {
    #[cfg(test)]
    observation_gate: Option<Arc<tests::OwnerObservationGate>>,
    master: OwnedFd,
    pid: Option<ProcessId>,
    child: Arc<Mutex<TerminalChild>>,
    ended: Arc<AtomicBool>,
    input_closed: AtomicBool,
    // A `dyn Stream + Send` is not `Sync`, and every other method here takes
    // `&self`: the `Mutex` is what makes the handle itself `Sync` without
    // giving `events` any actual contention to arbitrate, since
    // `TerminalHandle::events` already takes `&mut self`.
    events: Mutex<Option<TerminalEvents>>,
}

// Serializing signals with reaping keeps the owned child's PID from being
// recycled while cancellation still holds authority over its process group.
struct TerminalChild {
    child: std::process::Child,
    status: Option<ExitStatus>,
    descendants: TerminalDescendants,
}

#[derive(Default)]
struct TerminalDescendants {
    root: Option<ProcessId>,
    processes: Vec<ProcessEntry>,
    observed_at: Option<Instant>,
}

struct ObservedProcesses {
    at: Instant,
    table: Option<Vec<ProcessEntry>>,
}

static OBSERVED_PROCESSES: OnceLock<Mutex<Option<Arc<ObservedProcesses>>>> = OnceLock::new();

impl ObservedProcesses {
    fn capture() -> Arc<Self> {
        let mut observed = OBSERVED_PROCESSES
            .get_or_init(|| Mutex::new(None))
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(previous) = observed.as_ref()
            && previous.at.elapsed() < TRACKING_POLL_INTERVAL
        {
            return Arc::clone(previous);
        }
        let current = Arc::new(Self {
            at: Instant::now(),
            table: crate::process_lineage::NativeProcessLineage::snapshot().ok(),
        });
        *observed = Some(Arc::clone(&current));
        current
    }
}

impl TerminalDescendants {
    fn new(root: Option<ProcessId>) -> Self {
        let mut descendants = Self {
            root,
            processes: Vec::new(),
            observed_at: Some(Instant::now()),
        };
        let _ = descendants.refresh();
        descendants
    }

    fn apply_observation(&mut self, snapshot: &ObservedProcesses) {
        if self.observed_at.is_none_or(|previous| snapshot.at > previous)
            && let Some(table) = snapshot.table.as_ref()
        {
            let identity_conflict = self.has_identity_conflict(table);
            self.remember(table);
            if !identity_conflict {
                self.observed_at = Some(snapshot.at);
            }
            #[cfg(test)]
            natural_cleanup_test::observed(self, table);
        }
    }

    fn refresh(&mut self) -> Option<Vec<ProcessEntry>> {
        self.refresh_snapshot()
    }

    fn read_snapshot() -> Result<Vec<ProcessEntry>, trogonai_harness_host::LineageError> {
        #[cfg(test)]
        if tests::consume_unavailable_snapshot() {
            return Err(trogonai_harness_host::LineageError::Unreadable(
                "one explicitly armed test observation".to_owned(),
            ));
        }
        crate::process_lineage::NativeProcessLineage::snapshot()
    }

    fn refresh_snapshot(&mut self) -> Option<Vec<ProcessEntry>> {
        let table = Self::read_snapshot().ok()?;
        let identity_conflict = self.has_identity_conflict(&table);
        self.remember(&table);
        if !identity_conflict {
            self.observed_at = Some(Instant::now());
        }
        Some(table)
    }

    fn has_identity_conflict(&self, table: &[ProcessEntry]) -> bool {
        self.processes.iter().any(|known| {
            table
                .iter()
                .any(|live| live.pid == known.pid && live.identity != known.identity)
        })
    }

    fn refresh_for_cleanup(&mut self) -> Option<Vec<ProcessEntry>> {
        let prior = self.processes.clone();
        let table = self.refresh_snapshot();
        self.retain_uncontradicted(&prior);
        table
    }

    fn remember(&mut self, table: &[ProcessEntry]) {
        // Until reaping, the owned Child pins this PID and permits retrying a
        // failed initial identity observation without adopting a replacement.
        if self.processes.is_empty()
            && let Some(root) = table.iter().find(|entry| Some(entry.pid) == self.root)
        {
            self.processes.push(*root);
        }
        let root = self.processes.first().copied();
        self.processes.retain(|known| {
            root.as_ref().is_some_and(|root| same_process(root, known))
                || table.iter().any(|live| same_process(known, live))
                || table
                    .iter()
                    .any(|live| live.pid == known.pid && live.identity != known.identity)
        });
        loop {
            let before = self.processes.len();
            for entry in table {
                if self.processes.iter().any(|known| same_process(known, entry)) {
                    continue;
                }
                let parent_is_owned = self.processes.iter().any(|parent| {
                    entry.parent == Some(parent.pid)
                        && entry.parent_identity == Some(parent.identity)
                        && table.iter().any(|live| same_process(parent, live))
                });
                if parent_is_owned {
                    self.processes.push(*entry);
                }
            }
            if self.processes.len() == before {
                break;
            }
        }
    }

    fn signal(&mut self, signal: Signal) {
        if let Some(table) = self.discover() {
            self.signal_observed(signal, &table);
        }
    }

    /// Reads who is running now, with one retry, and adopts new descendants.
    fn discover(&mut self) -> Option<Vec<ProcessEntry>> {
        #[cfg(test)]
        detached_child_public_close_tests::note_tracked_before_refresh(self);
        let Some(table) = self.refresh_for_cleanup() else {
            return self.discover_known();
        };
        #[cfg(test)]
        tests::record_signal_identity_observation(&table);
        Some(table)
    }

    fn retain_uncontradicted(&mut self, prior: &[ProcessEntry]) {
        for entry in prior {
            let replaced = self
                .processes
                .iter()
                .any(|known| known.pid == entry.pid && known.identity != entry.identity);
            if replaced || self.processes.iter().any(|known| same_process(known, entry)) {
                continue;
            }
            self.processes.push(*entry);
        }
    }

    fn signal_known(&mut self, signal: Signal) {
        if let Some(table) = self.discover_known() {
            self.signal_observed(signal, &table);
        }
    }

    fn discover_known(&mut self) -> Option<Vec<ProcessEntry>> {
        let table = Self::read_snapshot().ok()?;
        let prior = self.processes.clone();
        self.remember(&table);
        self.retain_uncontradicted(&prior);
        #[cfg(test)]
        tests::record_signal_identity_observation(&table);
        Some(table)
    }

    /// Signals the tracked descendants, each one after the parent it was found
    /// through: a detached shell that outlived its child's signal would go on
    /// to its next command.
    fn signal_observed(&self, signal: Signal, table: &[ProcessEntry]) {
        for owned in self.processes.iter().skip(1) {
            if table.iter().any(|live| same_process(owned, live))
                && let Some(pid) = rustix::process::Pid::from_raw(owned.pid.get())
            {
                let _ = rustix::process::kill_process(pid, signal);
                #[cfg(test)]
                tests::cancelled_script_tests::after_descendant_signal();
            }
        }
    }

    /// Whether any tracked descendant (the root aside) is still running.
    #[cfg(test)]
    fn any_descendant_running(&mut self) -> bool {
        #[cfg(test)]
        let _liveness = confirmation_snapshot_test::liveness();
        let Ok(table) = Self::read_snapshot() else {
            // An unreadable table proves nothing, so this errs toward "still running".
            return true;
        };
        self.any_descendant_observed(&table)
    }

    fn any_descendant_observed(&self, table: &[ProcessEntry]) -> bool {
        self.processes
            .iter()
            .skip(1)
            .any(|owned| table.iter().any(|live| same_process(owned, live)))
    }

    fn confirmation_snapshot(&self) -> Option<Vec<ProcessEntry>> {
        let pids = self.processes.iter().skip(1).map(|entry| entry.pid).collect::<Vec<_>>();
        crate::process_lineage::NativeProcessLineage::snapshot_for(&pids).ok()
    }
}

fn same_process(left: &ProcessEntry, right: &ProcessEntry) -> bool {
    left.pid == right.pid && left.identity == right.identity
}

impl TerminalChild {
    fn apply_supervisor_observation(&mut self, snapshot: &ObservedProcesses) {
        if self.status.is_none() && self.descendants.root.is_some() {
            self.descendants.apply_observation(snapshot);
        }
    }

    fn has_exited(&self) -> std::io::Result<bool> {
        if self.status.is_some() {
            return Ok(true);
        }
        crate::process::leader_exited(&self.child, false)
    }

    fn poll(&mut self) -> Option<ExitStatus> {
        if self.status.is_none() {
            match self.has_exited() {
                Ok(true) => {
                    crate::process::signal_group(&self.child, crate::process::Escalation::Told);
                }
                Ok(false) | Err(_) => return None,
            }
            self.status = match self.child.try_wait() {
                Ok(Some(status)) => {
                    #[cfg(test)]
                    group_order_probe::record_poll_reap(&self.child);
                    self.descendants.root = None;
                    #[cfg(test)]
                    let _natural_cleanup = natural_cleanup_test::post_reap(self, status);
                    self.descendants.signal(Signal::KILL);
                    Some(crate::process::ended(status))
                }
                Ok(None) => None,
                Err(_) => Some(ExitStatus::Code(-1)),
            };
        }
        #[cfg(test)]
        natural_cleanup_test::cached(self);
        self.status
    }

    /// Signals the root's process group and then the tracked descendants.
    ///
    /// Signalling a descendant first would end the command a shell is waiting
    /// for while the shell is still free to run the next one. The descendants
    /// are looked up before the group signal, because a detached one can only
    /// be traced to the root while the root is alive.
    fn signal_tree(&mut self, escalation: crate::process::Escalation) {
        let signal = match escalation {
            crate::process::Escalation::Asked => Signal::TERM,
            crate::process::Escalation::Told => Signal::KILL,
        };
        let table = self.descendants.discover();
        // A reaped root's number can already lead another process group.
        if self.status.is_none() || self.descendants.root.is_some() {
            crate::process::signal_group(&self.child, escalation);
        }
        if let Some(table) = table {
            self.descendants.signal_observed(signal, &table);
        }
    }

    fn close(&mut self, deadline: Instant) {
        #[cfg(test)]
        confirmation_snapshot_test::prepare(self);
        #[cfg(test)]
        detached_child_public_close_tests::note_close_entry(self);
        if self.status.is_some() {
            // The supervisor already reaped the root and may have issued one
            // descendant KILL. Do not signal that process group again: its
            // pid can be reused. Descendants still need a kill and a wait.
            self.descendants.signal(Signal::KILL);
            self.wait_for_descendants_killed_until(Instant::now() + DESCENDANT_EXIT_GRACE);
            return;
        }
        if Instant::now() < deadline {
            self.signal_tree(crate::process::Escalation::Asked);
            while Instant::now() < deadline {
                if self.poll().is_some() {
                    break;
                }
                self.descendants.signal(Signal::TERM);
                thread::sleep(CLOSE_POLL_INTERVAL.min(deadline.saturating_duration_since(Instant::now())));
            }
        }
        self.signal_tree(crate::process::Escalation::Told);
        #[cfg(test)]
        detached_child_public_close_tests::after_root_group_kill(self);
        if self.status.is_none() {
            self.status = Some(match self.child.wait() {
                Ok(status) => {
                    self.descendants.root = None;
                    crate::process::ended(status)
                }
                Err(_) => ExitStatus::Code(-1),
            });
        }
        self.wait_for_descendants_killed_until(Instant::now() + DESCENDANT_EXIT_GRACE);
    }

    #[cfg(test)]
    fn wait_for_descendants_killed(&mut self, budget: Duration) {
        self.wait_for_descendants_killed_until(Instant::now() + budget);
    }

    /// Confirms every tracked descendant actually disappeared instead of
    /// trusting that sending it a kill was the same thing.
    fn wait_for_descendants_killed_until(&mut self, deadline: Instant) {
        #[cfg(test)]
        confirmation_snapshot_test::entered(self, deadline);
        loop {
            // The decision read and the kill read are separate. One omitted
            // row therefore cannot both erase the owner and authorize KILL,
            // and a following read can still see that same live descendant.
            let running = {
                #[cfg(test)]
                let _liveness = confirmation_snapshot_test::liveness();
                match self.descendants.refresh_for_cleanup().as_deref() {
                    Some(table) => self.descendants.any_descendant_observed(table),
                    None => self
                        .descendants
                        .confirmation_snapshot()
                        .is_none_or(|table| self.descendants.any_descendant_observed(&table)),
                }
            };
            // An omitted decision row must not prove an owned process dead.
            if !running
                && self
                    .descendants
                    .confirmation_snapshot()
                    .is_some_and(|table| !self.descendants.any_descendant_observed(&table))
            {
                return;
            }
            let exhausted = Instant::now() >= deadline;
            self.descendants.signal_known(Signal::KILL);
            if exhausted {
                return;
            }
            thread::sleep(CLOSE_POLL_INTERVAL);
        }
    }
}

#[async_trait]
impl TerminalHandle for NativeTerminalHandle {
    fn events(&mut self) -> Option<TerminalEvents> {
        self.events
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    async fn write(&self, bytes: &[u8]) -> Result<(), TerminalSessionError> {
        self.refuse_if_ended()?;
        if self.input_closed.load(Ordering::Acquire) {
            return Err(TerminalSessionError::Refused(
                "the terminal session input is closed".to_owned(),
            ));
        }
        pty::write_all_fd(&self.master, bytes, true).map_err(|error| TerminalSessionError::Refused(error.to_string()))
    }

    async fn close_input(&self) -> Result<(), TerminalSessionError> {
        self.refuse_if_ended()?;
        if self.input_closed.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let result = pty::write_eof(&self.master).map_err(|error| TerminalSessionError::Refused(error.to_string()));
        if result.is_err() {
            self.input_closed.store(false, Ordering::Release);
        }
        result
    }

    async fn resize(&self, size: TerminalSize) -> Result<(), TerminalSessionError> {
        self.refuse_if_ended()?;
        pty::resize_fd(&self.master, size).map_err(|error| TerminalSessionError::Refused(error.to_string()))
    }

    async fn signal(&self, signal: TerminalSignal) -> Result<(), TerminalSessionError> {
        self.refuse_if_ended()?;
        let child = self.child.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if child.status.is_some() {
            return Err(TerminalSessionError::Ended);
        }
        let Some(pid) = self.pid else {
            return Err(TerminalSessionError::Refused(
                "the command's process id was never learned".to_owned(),
            ));
        };
        crate::foreground_child::signal_group(pid, native_signal(signal))
            .map_err(|error| TerminalSessionError::Refused(error.to_string()))
    }

    async fn close(&self, grace: Duration) {
        let deadline = Instant::now() + grace;
        // `ended` is set when the supervisor reaps a natural exit, before
        // this method runs. Input is already refused. Descendant cleanup
        // still has to run: poll issues KILL once and does not wait.
        // The grace wait sleeps and reaps synchronously; running it inline
        // would block the caller's executor and serialize closes the caller
        // meant to run together under one shared deadline.
        let child = Arc::clone(&self.child);
        let ended = Arc::clone(&self.ended);
        let (closed, on_closed) = futures_channel::oneshot::channel();
        #[cfg(test)]
        let observation_gate = self.observation_gate.clone();
        #[cfg(test)]
        let probe = confirmation_snapshot_test::take();
        #[cfg(test)]
        let detached_discovery = detached_child_public_close_tests::take();
        thread::spawn(move || {
            #[cfg(test)]
            let _probe = confirmation_snapshot_test::activate(probe);
            #[cfg(test)]
            let _detached_discovery = detached_child_public_close_tests::activate(detached_discovery);
            #[cfg(test)]
            if let Some(gate) = &observation_gate {
                gate.observe_close_lock(&child);
            }
            {
                let mut child = child.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                child.close(deadline);
            }
            ended.store(true, Ordering::Release);
            let _ = closed.send(());
        });
        let _ = on_closed.await;
    }

    fn force_kill(&self) {
        // Reads `pid` rather than locking `child`, which a starved close thread may hold.
        if let Some(pid) = self.pid {
            let _ = crate::foreground_child::signal_group(pid, native_signal(TerminalSignal::Kill));
        }
    }
}

impl NativeTerminalHandle {
    fn refuse_if_ended(&self) -> Result<(), TerminalSessionError> {
        if self.ended.load(Ordering::Acquire) {
            Err(TerminalSessionError::Ended)
        } else {
            Ok(())
        }
    }
}

enum OutputDrain {
    CommandRunning(OwnedFd),
    CommandExited(OwnedFd),
    Descendants,
    ConfirmingEnd,
}

/// Reads `master` to its end, reporting each chunk as it arrives.
///
/// After observing command exit without reaping, drains again before
/// releasing the retained slave. Slave-holding descendants can keep the
/// stream open after the command itself has exited.
fn read_output(
    master: OwnedFd,
    slave: OwnedFd,
    sender: &mut Sender<Result<TerminalEvent, TerminalSessionError>>,
    ended: &AtomicBool,
    child: &Mutex<TerminalChild>,
) {
    let mut drain = OutputDrain::CommandRunning(slave);
    let mut buffer = [0_u8; READ_CHUNK_BYTES];
    loop {
        match io::read(&master, &mut buffer) {
            Ok(0) => return,
            Ok(count) => {
                let event = TerminalEvent::Output(buffer[..count].to_vec());
                // A lost subscriber must not release the still-open slave's
                // process-group identity anchor.
                let _ = send_waiting(sender, Ok(event));
            }
            Err(Errno::INTR) => continue,
            Err(errno) if errno == Errno::AGAIN || errno == Errno::WOULDBLOCK => {
                drain = match drain {
                    OutputDrain::CommandRunning(slave) => {
                        // Darwin can wait for the master to drain before a child exits.
                        // Close holds this mutex while reaping, so the reader must keep draining.
                        let exited = match child.try_lock() {
                            Ok(child) => child.has_exited(),
                            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner().has_exited(),
                            Err(std::sync::TryLockError::WouldBlock) => Ok(false),
                        };
                        match exited {
                            Ok(true) => OutputDrain::CommandExited(slave),
                            Ok(false) => {
                                thread::sleep(NONBLOCKING_READ_RETRY);
                                OutputDrain::CommandRunning(slave)
                            }
                            Err(error) => {
                                let _ = send_waiting(
                                    sender,
                                    Err(TerminalSessionError::Refused(format!(
                                        "the terminal command's exit could not be observed: {error}"
                                    ))),
                                );
                                return;
                            }
                        }
                    }
                    OutputDrain::CommandExited(slave) => {
                        drop(slave);
                        OutputDrain::Descendants
                    }
                    OutputDrain::Descendants => {
                        if ended.load(Ordering::Acquire) || terminal_hung_up(&master) {
                            OutputDrain::ConfirmingEnd
                        } else {
                            thread::sleep(NONBLOCKING_READ_RETRY);
                            OutputDrain::Descendants
                        }
                    }
                    OutputDrain::ConfirmingEnd => return,
                };
            }
            Err(_) => return,
        }
    }
}

fn terminal_hung_up(master: &OwnedFd) -> bool {
    let mut descriptors = [PollFd::new(master, PollFlags::IN)];
    let timeout = Timespec { tv_sec: 0, tv_nsec: 0 };
    poll(&mut descriptors, Some(&timeout)).is_ok()
        && descriptors[0]
            .revents()
            .intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL)
}

/// Duplicates `fd`, reporting a duplication failure the same way every other
/// failure to open this session is reported.
fn dup_refused(fd: &OwnedFd) -> Result<OwnedFd, TerminalSessionError> {
    io::fcntl_dupfd_cloexec(fd, 0).map_err(|error| TerminalSessionError::Refused(error.to_string()))
}

/// The process id `child` was started with, the same way
/// [`crate::foreground_child::NativeForegroundChildren`] learns its own.
fn process_id(child: &std::process::Child) -> Option<ProcessId> {
    i32::try_from(child.id()).ok().and_then(ProcessId::new)
}

/// Maps a terminal signal onto the platform signal that carries it.
fn native_signal(signal: TerminalSignal) -> Signal {
    match signal {
        TerminalSignal::Hangup => Signal::HUP,
        TerminalSignal::Interrupt => Signal::INT,
        TerminalSignal::Quit => Signal::QUIT,
        TerminalSignal::Terminate => Signal::TERM,
        TerminalSignal::Kill => Signal::KILL,
    }
}

#[cfg(test)]
mod detached_child_public_close_tests;

#[cfg(test)]
mod drain_tests;

#[cfg(test)]
pub(crate) mod confirmation_snapshot_test;

#[cfg(test)]
pub(crate) mod natural_cleanup_test;

#[cfg(test)]
pub(crate) mod group_order_probe;

#[cfg(test)]
pub(crate) mod observation_birth_tests;

#[cfg(test)]
mod tests;
