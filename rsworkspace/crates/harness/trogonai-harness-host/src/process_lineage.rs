//! Reading and signalling a tree of running processes.
//!
//! A process is identified by more than its number. Process ids are handed back
//! out after a process exits, so a tracker that remembers only a number can be
//! made to signal a stranger by waiting long enough. Everything here carries a
//! [`ProcessIdentity`] beside the [`ProcessId`] for that reason: the pair names
//! one run of one program, and comparing the pair is what tells a live child
//! from a number that has been reissued.

use async_trait::async_trait;

/// The number the operating system knows a process by.
///
/// A value object rather than an `i32`, because the platform calls take a
/// process id, a process group id and a thread id in the same integer type, and
/// two of those are not the third.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProcessId(i32);

impl ProcessId {
    /// A process id, if `raw` names one.
    ///
    /// Zero and negatives are refused. The platform reads them as "my own
    /// group", "every process" and "that group", which is a different question
    /// from the one this type asks.
    #[must_use]
    pub const fn new(raw: i32) -> Option<Self> {
        if raw > 0 { Some(Self(raw)) } else { None }
    }

    /// The number to hand back to the platform.
    #[must_use]
    pub const fn get(self) -> i32 {
        self.0
    }
}

impl std::fmt::Display for ProcessId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// The number the operating system knows a process group by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProcessGroupId(i32);

impl ProcessGroupId {
    /// A process group id, if `raw` names one.
    #[must_use]
    pub const fn new(raw: i32) -> Option<Self> {
        if raw > 0 { Some(Self(raw)) } else { None }
    }

    /// The number to hand back to the platform.
    #[must_use]
    pub const fn get(self) -> i32 {
        self.0
    }
}

impl std::fmt::Display for ProcessGroupId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// What tells one run of a program from the next run that reused its number.
///
/// The two variants are the two things a platform will say, and they are never
/// equal to each other: a host that answers in start ticks and a host that
/// answers in unique ids are not describing the same machine, so a value from
/// one must not match a value from the other even when the numbers coincide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProcessIdentity {
    /// When the process started, in whatever the host counts starts in.
    ///
    /// A number to compare, not a time to read: clock ticks since boot on one
    /// host, a wall-clock stamp on another. Comparing it across hosts is
    /// meaningless, and so is doing it, because a process tree is on one
    /// machine.
    StartedAt(u64),
    /// The number the kernel gave this run and will not reissue.
    UniqueId(u64),
}

/// One process, as the host found it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessEntry {
    /// The number it is running under.
    pub pid: ProcessId,
    /// The process that started it, if it still has one.
    pub parent: Option<ProcessId>,
    /// Which run of which program this is.
    pub identity: ProcessIdentity,
    /// Which run its parent was, where the host can say.
    ///
    /// This outlives the parent, which is the whole of its use: a process whose
    /// parent has exited has been handed to `init`, and its `parent` field no
    /// longer leads anywhere, but this still names who started it. A host that
    /// cannot answer says [`None`], and a tree rooted at a process that has
    /// already exited cannot then be walked any further.
    pub parent_identity: Option<ProcessIdentity>,
}

/// Which group a process is in, or why that could not be answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessGroupState {
    /// The group it is in.
    Found(ProcessGroupId),
    /// It exited before the question was asked.
    Vanished,
    /// The question could not be asked.
    ///
    /// Distinct from [`Self::Vanished`], because a caller reporting how much of
    /// a tree it managed to signal has finished the job in one case and not in
    /// the other.
    Unavailable,
}

/// The number the operating system knows a session by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionId(i32);

impl SessionId {
    /// A session id, if `raw` names one.
    #[must_use]
    pub const fn new(raw: i32) -> Option<Self> {
        if raw > 0 { Some(Self(raw)) } else { None }
    }

    /// The number to hand back to the platform.
    #[must_use]
    pub const fn get(self) -> i32 {
        self.0
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Which session a process is in, or why that could not be answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// The session it is in.
    Found(SessionId),
    /// It exited before the question was asked.
    Vanished,
    /// The question could not be asked.
    Unavailable,
}

/// How a command that finished on its own treats one process it left running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionStanding {
    /// Still in the command's session, so natural completion stops it.
    Attached,
    /// Moved to a session of its own, the POSIX way a program becomes a
    /// daemon, so natural completion leaves it running.
    Detached,
    /// Exited or replaced, so nothing remains to stop.
    Gone,
}

impl CompletionStanding {
    /// Where a process in `session` stands against `command_session`.
    ///
    /// A process whose session cannot be read stays attached, so missing
    /// evidence never lets something the command owns outlive it.
    #[must_use]
    pub fn of(command_session: SessionId, session: SessionState) -> Self {
        match session {
            SessionState::Found(found) if found == command_session => Self::Attached,
            SessionState::Found(_) => Self::Detached,
            SessionState::Vanished => Self::Gone,
            SessionState::Unavailable => Self::Attached,
        }
    }
}

/// What a signal a caller asked for means.
///
/// A closed set rather than the platform's number, because a tree walker sends
/// four of them and the rest of the table is not its business.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// Ask it to stop.
    Terminate,
    /// Stop it.
    Kill,
    /// What a keyboard interrupt sends.
    Interrupt,
    /// What a closed terminal sends.
    Hangup,
    /// What a keyboard quit sends.
    Quit,
    /// Suspend it, without asking it to notice.
    Stop,
    /// Start it running again.
    ///
    /// The one signal here that is not about ending something. A target started
    /// stopped, so that its process group could be read before it had a chance
    /// to exit, is let go with this.
    Continue,
}

impl Signal {
    /// The name this signal is written under.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Terminate => "TERM",
            Self::Kill => "KILL",
            Self::Interrupt => "INT",
            Self::Hangup => "HUP",
            Self::Quit => "QUIT",
            Self::Stop => "STOP",
            Self::Continue => "CONT",
        }
    }
}

impl std::fmt::Display for Signal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why the running processes could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LineageError {
    /// This host cannot enumerate processes at all.
    #[error("this host cannot read the process tree")]
    Unsupported,
    /// The host could have, and did not.
    #[error("the process tree could not be read: {0}")]
    Unreadable(String),
}

/// Why a signal was not delivered.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SignalError {
    /// It exited before the signal arrived, which is what was wanted anyway.
    #[error("the process had already exited")]
    Vanished,
    /// The signal could not be sent.
    #[error("the signal was refused: {0}")]
    Refused(String),
}

/// Reading and signalling the processes on this machine.
///
/// That parameter is this trait, and what was a test-only seam is the only way through.
#[async_trait]
pub trait ProcessLineage: Send + Sync {
    /// Every process this host can see, in no particular order.
    ///
    /// One reading rather than a question per process.
    async fn table(&self) -> Result<Vec<ProcessEntry>, LineageError>;

    /// Which group `pid` is in.
    async fn process_group(&self, pid: ProcessId) -> ProcessGroupState;

    /// Sends `signal` to `pid`.
    async fn signal(&self, pid: ProcessId, signal: Signal) -> Result<(), SignalError>;

    /// Sends `signal` to every process in `pid`'s own process group, as
    /// `kill(-pid, sig)` would.
    ///
    /// Distinct from [`Self::signal`], which reaches exactly `pid` and
    /// nothing else that shares its group. A caller that owns a process
    /// through being its session leader reaches the whole job it started
    /// this way, in one call, rather than by re-deriving the group id and
    /// negating it itself.
    async fn signal_group(&self, pid: ProcessId, signal: Signal) -> Result<(), SignalError>;

    /// Whether nothing at all is left in `pid`'s own process group.
    ///
    /// Asked with the existence probe `kill(-pid, 0)`, not by reading the
    /// table: a caller that has just failed to confirm the run it meant to
    /// signal needs to know whether the group it was aiming at is gone, which
    /// is a different question from which group one process is in
    /// ([`Self::process_group`]) and outlives the group's leader.
    ///
    /// A group holding a process this caller may not signal is still there,
    /// and so, by default, is one this host cannot ask about: reporting a loss
    /// nobody observed would let a caller treat a failure to reach a live job
    /// as the job having finished.
    async fn process_group_missing(&self, pid: ProcessId) -> bool {
        let _ = pid;
        false
    }

    /// Which session `pid` is in.
    ///
    /// A host that cannot ask answers [`SessionState::Unavailable`], which
    /// every caller reads as "still the command's own".
    async fn session(&self, pid: ProcessId) -> SessionState {
        let _ = pid;
        SessionState::Unavailable
    }

    /// The process asking.
    ///
    /// A tree walk that reaches the asking process and signals it kills the
    /// asker, so it is named here in order to be skipped.
    fn own_pid(&self) -> Option<ProcessId>;
}

/// Whether `pid` names a process the host can still see.
///
/// A number nothing is running under answers false; a table the host cannot read is treated the
/// same way.
pub async fn process_is_alive(lineage: &dyn ProcessLineage, pid: ProcessId) -> bool {
    let Ok(table) = lineage.table().await else {
        return false;
    };
    table.iter().any(|entry| entry.pid == pid)
}

/// A process lineage seam for hosts with none to read or signal.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoProcessLineage;

#[async_trait]
impl ProcessLineage for NoProcessLineage {
    async fn table(&self) -> Result<Vec<ProcessEntry>, LineageError> {
        Err(LineageError::Unsupported)
    }

    async fn process_group(&self, _pid: ProcessId) -> ProcessGroupState {
        ProcessGroupState::Unavailable
    }

    async fn signal(&self, _pid: ProcessId, _signal: Signal) -> Result<(), SignalError> {
        Err(SignalError::Refused(String::from("this host cannot signal processes")))
    }

    async fn signal_group(&self, _pid: ProcessId, _signal: Signal) -> Result<(), SignalError> {
        Err(SignalError::Refused(String::from("this host cannot signal processes")))
    }

    fn own_pid(&self) -> Option<ProcessId> {
        None
    }
}

#[cfg(test)]
mod tests {
    use futures_executor::block_on;

    use super::*;

    #[test]
    fn a_host_with_no_process_lineage_answers_unsupported_everywhere() {
        let lineage = NoProcessLineage;
        let pid = ProcessId::new(1).expect("a static process id");

        assert_eq!(block_on(lineage.table()), Err(LineageError::Unsupported));
        assert_eq!(block_on(lineage.process_group(pid)), ProcessGroupState::Unavailable);
        assert!(block_on(lineage.signal(pid, Signal::Terminate)).is_err());
        assert!(block_on(lineage.signal_group(pid, Signal::Terminate)).is_err());
        assert_eq!(lineage.own_pid(), None);
    }

    #[test]
    fn a_process_nobody_is_running_under_is_not_alive() {
        let lineage = NoProcessLineage;
        let absent = ProcessId::new(0x7fff_fffe).expect("a static process id");

        assert!(!block_on(process_is_alive(&lineage, absent)));
    }

    #[test]
    fn natural_completion_detaches_only_processes_that_left_the_command_session() {
        let command = SessionId::new(500).expect("a static session id");
        let other = SessionId::new(700).expect("a static session id");

        assert_eq!(
            CompletionStanding::of(command, SessionState::Found(command)),
            CompletionStanding::Attached
        );
        assert_eq!(
            CompletionStanding::of(command, SessionState::Found(other)),
            CompletionStanding::Detached
        );
        assert_eq!(
            CompletionStanding::of(command, SessionState::Unavailable),
            CompletionStanding::Attached
        );
        assert_eq!(
            CompletionStanding::of(command, SessionState::Vanished),
            CompletionStanding::Gone
        );
    }

    #[test]
    fn a_host_with_no_process_lineage_cannot_say_which_session_anything_is_in() {
        let pid = ProcessId::new(1).expect("a static process id");

        assert_eq!(block_on(NoProcessLineage.session(pid)), SessionState::Unavailable);
    }
}
