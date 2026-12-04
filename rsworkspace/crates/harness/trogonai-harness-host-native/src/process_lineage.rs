//! Reading and signalling this machine's processes.
//!
//! The Linux half is file reads and is done the same way here. The macOS half is not: `proc_pidinfo`, `proc_listchildpids` and `proc_listallpids` are C entry points this workspace cannot declare, because it denies `unsafe`, so what a process table looks like is asked of `ps` instead.
//!
//! That trade costs one thing, and it is named in [`Self::table`]: the identity
//! of a parent that has already exited. `libproc` records it on the child, and
//! nothing a process reports about itself in `/proc` or through `ps` carries
//! it, so a run whose own root is gone cannot be followed further here.
//!
//! Every method blocks the calling thread, on the same terms as
//! [`crate::process::NativeProcessSpawn`].

use std::collections::HashMap;
#[cfg(not(target_os = "linux"))]
use std::hash::{Hash, Hasher};
#[cfg(not(target_os = "linux"))]
use std::process::Command;

use async_trait::async_trait;
use rustix::io::Errno;
use rustix::process::{
    Pid, Signal as RawSignal, getpgid, getpid, getsid, kill_process, kill_process_group, test_kill_process_group,
};
use trogonai_harness_host::{
    LineageError, ProcessEntry, ProcessGroupId, ProcessGroupState, ProcessId, ProcessIdentity, ProcessLineage,
    SessionId, SessionState, Signal, SignalError,
};

/// The processes running on this machine.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeProcessLineage;

impl NativeProcessLineage {
    /// A reader of this machine's process table.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    pub(crate) fn snapshot() -> Result<Vec<ProcessEntry>, LineageError> {
        #[cfg(test)]
        crate::terminal_session::observation_birth_tests::before_acquisition()?;
        #[cfg(test)]
        crate::terminal_session::confirmation_snapshot_test::before_acquisition()?;
        // Scripted confirmation already names one live pid. A full table read
        // spends the original grace before that phase can see the row.
        #[cfg(test)]
        let mut entries = match crate::terminal_session::confirmation_snapshot_test::scripted_target() {
            Some(pid) => read_target_row(pid)?,
            None => read_table()?,
        };
        #[cfg(not(test))]
        let mut entries = read_table()?;
        let identities: HashMap<i32, ProcessIdentity> =
            entries.iter().map(|entry| (entry.pid.get(), entry.identity)).collect();
        for entry in &mut entries {
            entry.parent_identity = entry.parent.and_then(|parent| identities.get(&parent.get()).copied());
        }
        #[cfg(test)]
        let entries = crate::terminal_session::confirmation_snapshot_test::filter(entries)?;
        #[cfg(test)]
        let entries = crate::terminal_session::natural_cleanup_test::filter(entries)?;
        Ok(entries)
    }

    /// Reads fresh identities for the selected processes without changing ownership.
    pub(crate) fn snapshot_for(pids: &[ProcessId]) -> Result<Vec<ProcessEntry>, LineageError> {
        if pids.is_empty() {
            return Ok(Vec::new());
        }
        #[cfg(test)]
        crate::terminal_session::confirmation_snapshot_test::before_acquisition()?;
        #[cfg(target_os = "linux")]
        {
            let entries = pids
                .iter()
                .map(
                    |pid| match std::fs::read_to_string(format!("/proc/{}/stat", pid.get())) {
                        Ok(stat) => Ok(parse_linux_stat(*pid, &stat)),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                        Err(error) => Err(LineageError::Unreadable(error.to_string())),
                    },
                )
                .collect::<Result<Vec<_>, LineageError>>()?
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
            #[cfg(test)]
            let entries = crate::terminal_session::confirmation_snapshot_test::filter(entries)?;
            Ok(entries)
        }
        #[cfg(not(target_os = "linux"))]
        {
            // A multi-PID ps selector costs more than one complete table read.
            let entries = read_table()?
                .into_iter()
                .filter(|entry| pids.contains(&entry.pid))
                .collect::<Vec<_>>();
            #[cfg(test)]
            let entries = crate::terminal_session::confirmation_snapshot_test::filter(entries)?;
            Ok(entries)
        }
    }

    /// Which session `pid` is in, asked with `getsid`.
    pub(crate) fn session_of(pid: ProcessId) -> SessionState {
        let Some(raw) = Pid::from_raw(pid.get()) else {
            return SessionState::Unavailable;
        };
        match getsid(Some(raw)) {
            Ok(session) => {
                SessionId::new(session.as_raw_nonzero().get()).map_or(SessionState::Unavailable, SessionState::Found)
            }
            Err(Errno::SRCH) => SessionState::Vanished,
            Err(_) => SessionState::Unavailable,
        }
    }
}

#[async_trait]
impl ProcessLineage for NativeProcessLineage {
    /// Every process this user can see.
    ///
    /// [`ProcessEntry::parent_identity`] is filled from the parent's own row when there is one, and is [`None`] when the parent has exited.
    async fn table(&self) -> Result<Vec<ProcessEntry>, LineageError> {
        Self::snapshot()
    }

    async fn process_group(&self, pid: ProcessId) -> ProcessGroupState {
        let Some(raw) = Pid::from_raw(pid.get()) else {
            return ProcessGroupState::Unavailable;
        };
        match getpgid(Some(raw)) {
            Ok(group) => ProcessGroupId::new(group.as_raw_nonzero().get())
                .map_or(ProcessGroupState::Unavailable, ProcessGroupState::Found),
            Err(Errno::SRCH) => ProcessGroupState::Vanished,
            Err(_) => ProcessGroupState::Unavailable,
        }
    }

    async fn session(&self, pid: ProcessId) -> SessionState {
        Self::session_of(pid)
    }

    async fn signal(&self, pid: ProcessId, signal: Signal) -> Result<(), SignalError> {
        let raw = Pid::from_raw(pid.get()).ok_or_else(|| SignalError::Refused(String::from("not a process id")))?;
        match kill_process(raw, raw_signal(signal)) {
            Ok(()) => Ok(()),
            Err(Errno::SRCH) => Err(SignalError::Vanished),
            Err(error) => Err(SignalError::Refused(error.to_string())),
        }
    }

    /// `kill(-pid, sig)`.
    async fn signal_group(&self, pid: ProcessId, signal: Signal) -> Result<(), SignalError> {
        let raw = Pid::from_raw(pid.get()).ok_or_else(|| SignalError::Refused(String::from("not a process id")))?;
        match kill_process_group(raw, raw_signal(signal)) {
            Ok(()) => Ok(()),
            Err(Errno::SRCH) => Err(SignalError::Vanished),
            Err(error) => Err(SignalError::Refused(error.to_string())),
        }
    }

    /// `kill(-pid, 0)`.
    async fn process_group_missing(&self, pid: ProcessId) -> bool {
        let Some(raw) = Pid::from_raw(pid.get()) else {
            return false;
        };
        matches!(test_kill_process_group(raw), Err(Errno::SRCH))
    }

    fn own_pid(&self) -> Option<ProcessId> {
        ProcessId::new(getpid().as_raw_nonzero().get())
    }
}

const fn raw_signal(signal: Signal) -> RawSignal {
    match signal {
        Signal::Terminate => RawSignal::TERM,
        Signal::Kill => RawSignal::KILL,
        Signal::Interrupt => RawSignal::INT,
        Signal::Hangup => RawSignal::HUP,
        Signal::Quit => RawSignal::QUIT,
        Signal::Stop => RawSignal::STOP,
        Signal::Continue => RawSignal::CONT,
    }
}

#[cfg(target_os = "linux")]
fn read_table() -> Result<Vec<ProcessEntry>, LineageError> {
    let directory = std::fs::read_dir("/proc").map_err(|error| LineageError::Unreadable(error.to_string()))?;
    let mut entries = Vec::new();
    for child in directory.flatten() {
        let Some(pid) = child
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<i32>().ok())
            .and_then(ProcessId::new)
        else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        if let Some(entry) = parse_linux_stat(pid, &stat) {
            entries.push(entry);
        }
    }
    Ok(entries)
}

/// Whether the process at `pid` has exited, whether or not it has been reaped.
///
/// A zombie counts as exited, for the reason the snapshot skips one: it is
/// only waiting for its parent, or whatever reaps orphans, to collect it, and
/// its number cannot be handed to another process until then. A state that
/// cannot be read counts as still running, so a caller waiting for an exit
/// never stops waiting on a guess.
#[cfg(target_os = "linux")]
pub(crate) fn has_exited(pid: ProcessId) -> bool {
    match std::fs::read_to_string(format!("/proc/{}/stat", pid.get())) {
        Ok(stat) => stat
            .rfind(')')
            .and_then(|paren| stat[paren + 1..].split_whitespace().next())
            .is_some_and(|state| matches!(state, "Z" | "X")),
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Whether the process at `pid` has exited, whether or not it has been reaped.
///
/// A zombie counts as exited, for the reason the snapshot skips one: it is
/// only waiting for its parent, or whatever reaps orphans, to collect it, and
/// its number cannot be handed to another process until then. A state that
/// cannot be read counts as still running, so a caller waiting for an exit
/// never stops waiting on a guess.
#[cfg(not(target_os = "linux"))]
pub(crate) fn has_exited(pid: ProcessId) -> bool {
    let Ok(output) = Command::new("/bin/ps")
        .args(["-o", "state=", "-p", &pid.get().to_string()])
        .output()
    else {
        return false;
    };
    let state = String::from_utf8_lossy(&output.stdout);
    let state = state.trim();
    // `ps` exits non-zero with no row once the process is gone.
    (state.is_empty() && !output.status.success()) || state.starts_with('Z')
}

/// Reads one `/proc/<pid>/stat` line, skipping a zombie: it has already
/// exited and is only waiting to be reaped, so a caller asking "is this
/// still running" should hear no.
///
/// The program name sits in the third field wrapped in parentheses and may hold
/// spaces and parentheses of its own, so the fields are counted from the last
/// `)` rather than from the start. The state char comes right after that,
/// then the parent's number one field along, and the start time nineteen
/// more along from there.
#[cfg(target_os = "linux")]
fn parse_linux_stat(pid: ProcessId, stat: &str) -> Option<ProcessEntry> {
    let tail = &stat[stat.rfind(')')? + 1..];
    let mut fields = tail.split_whitespace();
    if fields.next()? == "Z" {
        return None;
    }
    let parent = fields.next()?.parse::<i32>().ok().and_then(ProcessId::new);
    let started_at = fields.nth(17)?.parse::<u64>().ok()?;
    Some(ProcessEntry {
        pid,
        parent,
        identity: ProcessIdentity::StartedAt(started_at),
        parent_identity: None,
    })
}

#[cfg(not(target_os = "linux"))]
fn read_table() -> Result<Vec<ProcessEntry>, LineageError> {
    let output = Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid=,state=,lstart="])
        .output()
        .map_err(|error| LineageError::Unreadable(error.to_string()))?;
    if !output.status.success() {
        return Err(LineageError::Unreadable(format!("ps exited {}", output.status)));
    }
    let listing = String::from_utf8(output.stdout).map_err(|error| LineageError::Unreadable(error.to_string()))?;
    Ok(listing.lines().filter_map(parse_ps_row).collect())
}

/// One fresh row for a pid the confirmation probe already observed alive.
///
/// Missing, zombie, or a failed query is an error. An empty table would look
/// like the omission the probe scripts on purpose.
#[cfg(all(test, target_os = "linux"))]
fn read_target_row(pid: ProcessId) -> Result<Vec<ProcessEntry>, LineageError> {
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", pid.get()))
        .map_err(|error| LineageError::Unreadable(format!("target {} unreadable: {error}", pid.get())))?;
    parse_linux_stat(pid, &stat)
        .map(|entry| vec![entry])
        .ok_or_else(|| LineageError::Unreadable(format!("target {} has no live row", pid.get())))
}

#[cfg(all(test, not(target_os = "linux")))]
fn read_target_row(pid: ProcessId) -> Result<Vec<ProcessEntry>, LineageError> {
    let output = Command::new("/bin/ps")
        .args(["-p", &pid.get().to_string(), "-o", "pid=,ppid=,state=,lstart="])
        .output()
        .map_err(|error| LineageError::Unreadable(format!("target {} query failed: {error}", pid.get())))?;
    if !output.status.success() {
        return Err(LineageError::Unreadable(format!(
            "target {} ps exited {}",
            pid.get(),
            output.status
        )));
    }
    let listing = String::from_utf8(output.stdout)
        .map_err(|error| LineageError::Unreadable(format!("target {} listing: {error}", pid.get())))?;
    let mut rows = listing.lines().filter_map(parse_ps_row);
    let Some(entry) = rows.next() else {
        return Err(LineageError::Unreadable(format!(
            "target {} has no live row",
            pid.get()
        )));
    };
    if entry.pid != pid || rows.next().is_some() {
        return Err(LineageError::Unreadable(format!(
            "target {} query did not return that one row",
            pid.get()
        )));
    }
    Ok(vec![entry])
}

/// Reads one `pid ppid state lstart` row, skipping a zombie (`state` starting
/// with `Z`): it has already exited and is only waiting to be reaped, so a
/// caller asking "is this still running" should hear no.
///
/// `lstart` is a date with spaces in it and is asked for last for that reason:
/// everything after the third column is the stamp. It is hashed rather than
/// parsed, because what it is for is telling one run from the next run that
/// took its number, and two runs that started in the same second under the same
/// number were never going to be told apart by a clock anyway.
#[cfg(not(target_os = "linux"))]
fn parse_ps_row(row: &str) -> Option<ProcessEntry> {
    let mut columns = row.split_whitespace();
    let pid = columns.next()?.parse::<i32>().ok().and_then(ProcessId::new)?;
    let parent = columns.next()?.parse::<i32>().ok().and_then(ProcessId::new);
    if columns.next()?.starts_with('Z') {
        return None;
    }
    let started: Vec<&str> = columns.collect();
    if started.is_empty() {
        return None;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    started.join(" ").hash(&mut hasher);
    Some(ProcessEntry {
        pid,
        parent,
        identity: ProcessIdentity::StartedAt(hasher.finish()),
        parent_identity: None,
    })
}

#[cfg(test)]
mod tests;
