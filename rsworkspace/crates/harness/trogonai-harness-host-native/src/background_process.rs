//! Starting a command on this machine and walking away from it.
//!
//! A background command has to be recorded before it runs, or a crash between starting it and
//! writing it down leaves a process nobody knows about. So it is started blocked: a shell
//! wrapper prints one byte to say it is up, then reads one byte and the command text before it
//! runs anything. Everything between those two moments is a window in which the command can
//! still be called off having done nothing.
//!
//! The wrapper is the only part that must be exactly right. It refuses to run
//! unless the byte it reads is the release byte, so a pipe that closed, or that
//! carried anything else, ends the wrapper with a status of its own rather than
//! running a command nobody authorised.
//!
//! This workspace denies `unsafe`, so the start time is asked of `ps` and `date`, and signals go through `rustix`, which offers them safely. What that costs is named on [`capture_macos_token`]: one second of resolution instead of one microsecond.
//!
//! Every method blocks the calling thread, on the same terms as
//! [`crate::process_lineage::NativeProcessLineage`].

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::process::{Child, ChildStderr, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};
use trogonai_harness_types::process_token::TokenMatch;

use rustix::io::Errno;
use rustix::process::{Pid, Signal as RawSignal, kill_process, kill_process_group, test_kill_process};
use trogonai_harness_host::background_process::{
    BackgroundProcessError, BackgroundProcesses, Cleanup, Isolation, OwnedProcess, PreparedProcess, SpawnRequest,
};
use trogonai_harness_host::{Tracer, trace_log};
use trogonai_harness_types::process_token::ProcessInstanceToken;

mod constants;
use constants::{
    FAILED_HANDSHAKE_CLEANUP, POLL_INTERVAL, PROCESS_TABLE_LIMIT, READY_BYTE, RELEASE_BYTE, TERMINATION_GRACE,
    TRACE_SCOPE, TREE_POLL_INTERVAL, WRAPPER,
};

/// Background commands on this machine.
#[derive(Debug)]
pub struct NativeBackgroundProcesses {
    tracer: Tracer,
}

impl NativeBackgroundProcesses {
    /// Background commands, recording what it could not find out under `tracer`.
    #[must_use]
    pub const fn new(tracer: Tracer) -> Self {
        Self { tracer }
    }
}

impl BackgroundProcesses for NativeBackgroundProcesses {
    fn spawn_prepared(&self, request: SpawnRequest<'_>) -> Result<Box<dyn PreparedProcess>, BackgroundProcessError> {
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(request.log)
            .map_err(|_| BackgroundProcessError::SpawnFailed)?;

        let mut command = match request.isolation {
            Isolation::None => Command::new("sh"),
            Isolation::MacosProfile(profile) => {
                if !cfg!(target_os = "macos") {
                    return Err(BackgroundProcessError::Unsupported);
                }
                let mut confined = Command::new("/usr/bin/sandbox-exec");
                confined.arg("-f").arg(profile).arg("sh");
                confined
            }
        };
        command
            .arg("-lc")
            .arg(WRAPPER)
            .arg("trogonai-background")
            .current_dir(request.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::from(log))
            .stderr(Stdio::piped());

        let mut child = command.spawn().map_err(|_| BackgroundProcessError::SpawnFailed)?;
        let pid = child.id().to_string();
        let release = child.stdin.take().ok_or(BackgroundProcessError::SpawnFailed)?;
        let ready = child.stderr.take().ok_or(BackgroundProcessError::SpawnFailed)?;

        let mut prepared = Prepared {
            child: Some(child),
            ready: Some(ready),
            release: Some(release),
            pid,
        };

        let mut announcement = [0_u8; 1];
        let announced = prepared
            .ready
            .as_mut()
            .ok_or(BackgroundProcessError::SpawnFailed)?
            .read(&mut announcement);
        match announced {
            Ok(1) if announcement[0] == READY_BYTE => {}
            Ok(_) => return Err(prepared.failed_handshake(BackgroundProcessError::WrapperNotReady)),
            Err(error) => {
                return Err(prepared.failed_handshake(BackgroundProcessError::failed(error.to_string())));
            }
        }
        Ok(Box::new(prepared))
    }

    fn capture_token(&self, pid: &str) -> Result<ProcessInstanceToken, BackgroundProcessError> {
        let pid: i32 = pid.parse().map_err(|_| BackgroundProcessError::InvalidPid)?;
        if cfg!(target_os = "linux") {
            capture_linux_token(pid)
        } else if cfg!(target_os = "macos") {
            capture_macos_token(pid)
        } else {
            Err(BackgroundProcessError::IdentityUnsupported)
        }
    }

    fn signal_process(&self, pid: &str, expected: &ProcessInstanceToken) -> Result<(), BackgroundProcessError> {
        self.signal_tree(pid, expected, DescendantInspection::BestEffort)
    }
}

enum DescendantInspection {
    Required,
    BestEffort,
}

impl NativeBackgroundProcesses {
    /// Signals the process tree only if its descendants can be enumerated.
    pub fn signal_process_requiring_inspection(
        &self,
        pid: &str,
        expected: &ProcessInstanceToken,
    ) -> Result<(), BackgroundProcessError> {
        self.signal_tree(pid, expected, DescendantInspection::Required)
    }

    fn signal_tree(
        &self,
        pid: &str,
        expected: &ProcessInstanceToken,
        inspection: DescendantInspection,
    ) -> Result<(), BackgroundProcessError> {
        match self.match_token(pid, expected) {
            TokenMatch::Matched => {}
            TokenMatch::Missing | TokenMatch::Mismatched => {
                return Err(BackgroundProcessError::IdentityMismatch);
            }
            TokenMatch::Unavailable => {
                return Err(BackgroundProcessError::IdentityIndeterminate);
            }
        }
        let pid: i32 = pid.parse().map_err(|_| BackgroundProcessError::InvalidPid)?;
        let root = TrackedSignalTarget {
            pid,
            token: expected.clone(),
        };
        let descendant_pids = match collect_descendant_pids(pid) {
            Ok(found) => found,
            Err(cause) if matches!(inspection, DescendantInspection::Required) => return Err(cause),
            Err(cause) => {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "could not inspect background process descendants pid={pid} err={cause}"
                );
                Vec::new()
            }
        };
        self.signal_pid_tree(root, &descendant_pids)
    }

    /// Ends the tree under `root`, gently first and then not.
    ///
    /// The process group goes first, then every descendant `ps` reported, then
    /// the root itself, because a command that started its own children in its
    /// own group is not reached by signalling the root alone. A tree that is
    /// still there after the grace period is killed outright.
    fn signal_pid_tree(
        &self,
        root: TrackedSignalTarget,
        descendant_pids: &[i32],
    ) -> Result<(), BackgroundProcessError> {
        self.require_current_target(&root)?;
        let descendants: Vec<_> = descendant_pids
            .iter()
            .filter_map(|&pid| {
                self.capture_token(&pid.to_string())
                    .ok()
                    .map(|token| TrackedSignalTarget { pid, token })
            })
            .collect();
        self.require_current_target(&root)?;

        let mut signalled = false;
        let mut first_error: Option<BackgroundProcessError> = None;
        if self.target_is_current(&root) {
            send_to_group(root.pid, RawSignal::TERM, &mut signalled, &mut first_error);
        }
        for target in &descendants {
            self.signal_current(target, RawSignal::TERM, &mut signalled, &mut first_error);
        }
        self.signal_current(&root, RawSignal::TERM, &mut signalled, &mut first_error);
        if !signalled {
            return Err(first_error.unwrap_or(BackgroundProcessError::ProcessNotFound));
        }

        wait_for_process_tree_exit(root.pid, descendant_pids, TERMINATION_GRACE, std::thread::sleep);
        let mut force_killed = false;
        for target in &descendants {
            if !is_pid_running(target.pid) {
                continue;
            }
            self.signal_current(target, RawSignal::KILL, &mut force_killed, &mut first_error);
        }
        if is_pid_running(root.pid) {
            self.signal_current(&root, RawSignal::KILL, &mut force_killed, &mut first_error);
        }
        if force_killed {
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "force-killed lingering background process tree pid={}",
                root.pid
            );
        }
        Ok(())
    }

    fn target_is_current(&self, target: &TrackedSignalTarget) -> bool {
        matches!(
            self.match_token(&target.pid.to_string(), &target.token),
            trogonai_harness_types::process_token::TokenMatch::Matched
        )
    }

    fn require_current_target(&self, target: &TrackedSignalTarget) -> Result<(), BackgroundProcessError> {
        match self.match_token(&target.pid.to_string(), &target.token) {
            trogonai_harness_types::process_token::TokenMatch::Matched => Ok(()),
            trogonai_harness_types::process_token::TokenMatch::Missing
            | trogonai_harness_types::process_token::TokenMatch::Mismatched => {
                Err(BackgroundProcessError::IdentityMismatch)
            }
            trogonai_harness_types::process_token::TokenMatch::Unavailable => {
                Err(BackgroundProcessError::IdentityIndeterminate)
            }
        }
    }

    fn signal_current(
        &self,
        target: &TrackedSignalTarget,
        signal: RawSignal,
        signalled: &mut bool,
        first_error: &mut Option<BackgroundProcessError>,
    ) {
        if self.target_is_current(target) {
            send_signal(target.pid, signal, signalled, first_error);
        }
    }
}

#[derive(Debug)]
struct TrackedSignalTarget {
    pid: i32,
    token: ProcessInstanceToken,
}

/// A wrapper that is up and has not been told what to run.
#[derive(Debug)]
struct Prepared {
    child: Option<Child>,
    ready: Option<ChildStderr>,
    release: Option<ChildStdin>,
    pid: String,
}

impl Prepared {
    /// Closes the pipes the wrapper is waiting on.
    fn close_controls(&mut self) {
        self.release = None;
        self.ready = None;
    }

    /// Waits for the wrapper this adapter still owns to exit and reaps it.
    fn wait_for_owned_exit(&mut self, timeout: Duration) -> bool {
        let started = Instant::now();
        loop {
            let Some(child) = self.child.as_mut() else {
                return true;
            };
            // Process id liveness includes zombies, so reap the child directly
            // rather than asking whether the process id is still taken.
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => {
                    self.child = None;
                    return true;
                }
                Ok(None) => {}
            }
            if started.elapsed() >= timeout {
                return false;
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    /// Cleans up a wrapper that never announced itself, and says why.
    fn failed_handshake(&mut self, cause: BackgroundProcessError) -> BackgroundProcessError {
        if self.close_and_wait(None, FAILED_HANDSHAKE_CLEANUP) == Cleanup::Confirmed {
            return cause;
        }
        self.detach_reaper();
        BackgroundProcessError::IdentityIndeterminate
    }
}

impl PreparedProcess for Prepared {
    fn pid(&self) -> &str {
        &self.pid
    }

    fn close_and_wait(&mut self, _token: Option<&ProcessInstanceToken>, timeout: Duration) -> Cleanup {
        self.close_controls();
        if self.wait_for_owned_exit(timeout) {
            Cleanup::Confirmed
        } else {
            Cleanup::TimedOut
        }
    }

    fn wait_for_exit(&mut self, _token: Option<&ProcessInstanceToken>, timeout: Duration) -> bool {
        self.wait_for_owned_exit(timeout)
    }

    fn detach_reaper(&mut self) -> bool {
        self.close_controls();
        let Some(mut child) = self.child.take() else {
            return true;
        };
        std::thread::Builder::new()
            .name(String::from("trogonai-background-reaper"))
            .spawn(move || {
                let _ = child.wait();
            })
            .is_ok()
    }

    fn release(&mut self, original_command: &str) -> Result<Box<dyn OwnedProcess>, BackgroundProcessError> {
        let Some(mut release) = self.release.take() else {
            return Err(BackgroundProcessError::SpawnFailed);
        };
        let sent = release
            .write_all(&[RELEASE_BYTE, b'\n'])
            .and_then(|()| release.write_all(original_command.as_bytes()));
        if let Err(error) = sent {
            self.release = Some(release);
            return Err(BackgroundProcessError::failed(error.to_string()));
        }
        drop(release);
        self.ready = None;

        let Some(child) = self.child.take() else {
            return Err(BackgroundProcessError::SpawnFailed);
        };
        Ok(Box::new(Owned { child }))
    }
}

/// A wrapper that has been released and is running the command.
#[derive(Debug)]
struct Owned {
    child: Child,
}

impl OwnedProcess for Owned {
    fn wait(self: Box<Self>) {
        let mut owned = *self;
        let _ = owned.child.wait();
    }

    fn forget(self: Box<Self>) {
        let owned = *self;
        std::mem::forget(owned.child);
    }
}

/// Which run a Linux process id names.
///
/// The boot id changes when the machine restarts and the start time in
/// `/proc/<pid>/stat` changes when a process id is reused, so the two together
/// name a run rather than a slot.
fn capture_linux_token(pid: i32) -> Result<ProcessInstanceToken, BackgroundProcessError> {
    let boot_id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map_err(|_| BackgroundProcessError::IdentityUnavailable)?;
    let boot_id = normalized_hex(&boot_id).ok_or(BackgroundProcessError::IdentityUnavailable)?;

    // A process can disappear between the open and the read, which procfs
    // reports as an empty read rather than as an error.
    let stat =
        std::fs::read_to_string(format!("/proc/{pid}/stat")).map_err(|_| BackgroundProcessError::ProcessNotFound)?;
    if stat.is_empty() {
        return Err(BackgroundProcessError::ProcessNotFound);
    }

    // The second field is the executable name in parentheses and may contain
    // both spaces and parentheses, so the fields are counted from the last one.
    let close = stat.rfind(')').ok_or(BackgroundProcessError::IdentityUnavailable)?;
    let ticks = stat[close + 1..]
        .split_whitespace()
        .nth(19)
        .ok_or(BackgroundProcessError::IdentityUnavailable)?;
    ticks
        .parse::<u64>()
        .map_err(|_| BackgroundProcessError::IdentityUnavailable)?;

    format!("linux:{boot_id}:{ticks}")
        .parse()
        .map_err(|_| BackgroundProcessError::IdentityUnavailable)
}

/// Which run a macOS process id names.
///
/// `proc_pidinfo` is a C entry point this workspace cannot declare, so the start time comes from `ps` instead and the microseconds are always zero. Two runs of the same process id within the same second would therefore produce the same token; a process id is not reused that fast on a machine that has to wrap the whole pid space to get back to it.
fn capture_macos_token(pid: i32) -> Result<ProcessInstanceToken, BackgroundProcessError> {
    let session = run_capture(Command::new("/usr/sbin/sysctl").args(["-n", "kern.bootsessionuuid"]))
        .map_err(|_| BackgroundProcessError::IdentityUnavailable)?;
    let session = normalized_hex(&session).ok_or(BackgroundProcessError::IdentityUnavailable)?;

    let started = run_capture(Command::new("ps").args(["-p", &pid.to_string(), "-o", "lstart="]))
        .map_err(|_| BackgroundProcessError::ProcessNotFound)?;
    let started = started.trim();
    if started.is_empty() {
        return Err(BackgroundProcessError::ProcessNotFound);
    }
    let seconds = run_capture(Command::new("date").args(["-j", "-f", "%a %b %e %T %Y", started, "+%s"]))
        .map_err(|_| BackgroundProcessError::IdentityUnavailable)?;
    let seconds = seconds.trim();
    seconds
        .parse::<u64>()
        .map_err(|_| BackgroundProcessError::IdentityUnavailable)?;

    format!("macos:{session}:{seconds}:0")
        .parse()
        .map_err(|_| BackgroundProcessError::IdentityUnavailable)
}

/// A boot identifier as the token grammar spells it, or nothing.
///
/// A boot identifier is a UUID wherever it is read from, and the token carries
/// it as thirty-two lowercase hexadecimal digits with the dashes taken out.
fn normalized_hex(text: &str) -> Option<String> {
    let mut digits = String::with_capacity(32);
    for byte in text.trim().bytes() {
        if byte == b'-' {
            continue;
        }
        let lower = byte.to_ascii_lowercase();
        if !lower.is_ascii_hexdigit() || digits.len() == 32 {
            return None;
        }
        digits.push(char::from(lower));
    }
    (digits.len() == 32).then_some(digits)
}

/// Every process descended from `root`, deepest first.
///
/// Deepest first is what makes signalling the list safe: a child is signalled
/// before the parent that could otherwise reparent it away mid-walk.
fn collect_descendant_pids(root: i32) -> Result<Vec<i32>, BackgroundProcessError> {
    let table = run_capture(Command::new("ps").args(["-axo", "pid=,ppid="]))?;
    if table.len() > PROCESS_TABLE_LIMIT {
        return Err(BackgroundProcessError::failed("the process table is too large"));
    }

    let pairs: Vec<PidPair> = table
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            let parent = fields.next()?.parse().ok()?;
            Some(PidPair { pid, parent })
        })
        .collect();

    let mut descendants = Vec::new();
    append_descendants(&pairs, root, &mut descendants);
    Ok(descendants)
}

/// A process and the process it was started by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PidPair {
    pid: i32,
    parent: i32,
}

/// Adds everything under `parent` to `descendants`, deepest first.
fn append_descendants(pairs: &[PidPair], parent: i32, descendants: &mut Vec<i32>) {
    for pair in pairs {
        if pair.parent != parent {
            continue;
        }
        append_descendants(pairs, pair.pid, descendants);
        descendants.push(pair.pid);
    }
}

/// A process id the kernel would accept, when the text named one.
///
/// A process id read back from a record is only text until it is checked, and
/// nothing on this machine runs under a process id of zero or below.
fn process_id(pid: i32) -> Option<Pid> {
    if pid <= 0 {
        return None;
    }
    Pid::from_raw(pid)
}

/// Signals one process, remembering whether anything was reached.
fn send_signal(pid: i32, signal: RawSignal, signalled: &mut bool, first_error: &mut Option<BackgroundProcessError>) {
    let Some(raw) = process_id(pid) else {
        return;
    };
    match kill_process(raw, signal) {
        Ok(()) => *signalled = true,
        Err(Errno::SRCH) => {}
        Err(error) => {
            if first_error.is_none() {
                *first_error = Some(BackgroundProcessError::failed(error.to_string()));
            }
        }
    }
}

/// Signals the whole group `pid` leads, remembering whether it was reached.
fn send_to_group(pid: i32, signal: RawSignal, signalled: &mut bool, first_error: &mut Option<BackgroundProcessError>) {
    let Some(raw) = process_id(pid) else {
        return;
    };
    match kill_process_group(raw, signal) {
        Ok(()) => *signalled = true,
        Err(Errno::SRCH) => {}
        Err(error) => {
            if first_error.is_none() {
                *first_error = Some(BackgroundProcessError::failed(error.to_string()));
            }
        }
    }
}

/// Waits until nothing in the tree is running, or until `grace` has passed.
///
/// `pause` waits between two looks at the tree. A test passes its own, so it
/// can count the looks instead of timing them.
fn wait_for_process_tree_exit(root: i32, descendants: &[i32], grace: Duration, mut pause: impl FnMut(Duration)) {
    let started = Instant::now();
    while started.elapsed() < grace {
        if !any_tree_member_running(root, descendants) {
            return;
        }
        pause(TREE_POLL_INTERVAL);
    }
}

/// Whether anything in the tree is still there.
fn any_tree_member_running(root: i32, descendants: &[i32]) -> bool {
    is_pid_running(root) || descendants.iter().any(|&pid| is_pid_running(pid))
}

/// Whether the process at a process id is still running.
///
/// A process that has exited but has not been reaped is not running: it is
/// only waiting for its parent, or whatever reaps orphans, to collect it.
/// Treating it as ended cannot hide a different process, because its number
/// is not handed out again until it is reaped. Without this, a tree whose
/// members TERM already ended waited out the whole grace and was then
/// "force-killed" while its members were already dead.
///
/// The wrapper this adapter owns is still reaped rather than asked about.
fn is_pid_running(pid: i32) -> bool {
    let Some(raw) = process_id(pid) else {
        return false;
    };
    if matches!(test_kill_process(raw), Err(Errno::SRCH)) {
        return false;
    }
    trogonai_harness_host::process_lineage::ProcessId::new(pid)
        .is_some_and(|pid| !crate::process_lineage::has_exited(pid))
}

/// Runs a command and hands back what it wrote, when it succeeded.
fn run_capture(command: &mut Command) -> Result<String, BackgroundProcessError> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|error| BackgroundProcessError::failed(error.to_string()))?;
    if !output.status.success() {
        return Err(BackgroundProcessError::failed(format!(
            "{:?} did not succeed",
            command.get_program()
        )));
    }
    String::from_utf8(output.stdout).map_err(|_| BackgroundProcessError::failed("the output is not text"))
}

#[cfg(test)]
mod tests;
