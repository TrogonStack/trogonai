use std::process::Command;
use std::time::{Duration, Instant};

use rustix::io::Errno;
use rustix::process::{Pid, Signal as RawSignal, kill_process, kill_process_group, test_kill_process};
use trogonai_harness_host::background_process::{BackgroundProcessError, BackgroundProcesses};
use trogonai_harness_types::process_token::{ProcessInstanceToken, TokenMatch};

mod constants;

use constants::{PROCESS_TABLE_LIMIT, TERMINATION_GRACE, TREE_POLL_INTERVAL};

/// The shell tool's native process provider.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeShellProcesses;

impl BackgroundProcesses for NativeShellProcesses {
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
        match self.match_token(pid, expected) {
            TokenMatch::Matched => {}
            TokenMatch::Missing | TokenMatch::Mismatched => {
                return Err(BackgroundProcessError::IdentityMismatch);
            }
            TokenMatch::Unavailable => {
                return Err(BackgroundProcessError::IdentityIndeterminate);
            }
        }
        if !process_control_supported() {
            return Err(BackgroundProcessError::Unsupported);
        }
        let pid: i32 = pid.parse().map_err(|_| BackgroundProcessError::InvalidPid)?;
        signal_pid_tree(pid)
    }
}

fn process_control_supported() -> bool {
    cfg!(any(target_os = "linux", target_os = "macos"))
}

fn capture_linux_token(pid: i32) -> Result<ProcessInstanceToken, BackgroundProcessError> {
    let boot_id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map_err(|_| BackgroundProcessError::IdentityUnavailable)?;
    let boot_id = normalized_hex(&boot_id).ok_or(BackgroundProcessError::IdentityUnavailable)?;

    let stat =
        std::fs::read_to_string(format!("/proc/{pid}/stat")).map_err(|_| BackgroundProcessError::ProcessNotFound)?;
    if stat.is_empty() {
        return Err(BackgroundProcessError::ProcessNotFound);
    }

    let close = stat.rfind(')').ok_or(BackgroundProcessError::IdentityUnavailable)?;
    let ticks = stat[close + 1..]
        .split_whitespace()
        .nth(18)
        .ok_or(BackgroundProcessError::IdentityUnavailable)?;
    ticks
        .parse::<u64>()
        .map_err(|_| BackgroundProcessError::IdentityUnavailable)?;

    format!("linux:{boot_id}:{ticks}")
        .parse()
        .map_err(|_| BackgroundProcessError::IdentityUnavailable)
}

fn capture_macos_token(pid: i32) -> Result<ProcessInstanceToken, BackgroundProcessError> {
    let session = run_capture(Command::new("sysctl").args(["-n", "kern.bootsessionuuid"]))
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

fn signal_pid_tree(root: i32) -> Result<(), BackgroundProcessError> {
    let descendants = match collect_descendant_pids(root) {
        Ok(found) => found,
        Err(cause) => {
            return Err(cause);
        }
    };

    let mut signalled = false;
    let mut first_error: Option<BackgroundProcessError> = None;
    send_to_group(root, RawSignal::TERM, &mut signalled, &mut first_error);
    for &pid in &descendants {
        send_signal(pid, RawSignal::TERM, &mut signalled, &mut first_error);
    }
    send_signal(root, RawSignal::TERM, &mut signalled, &mut first_error);
    if !signalled {
        return Err(first_error.unwrap_or(BackgroundProcessError::ProcessNotFound));
    }

    wait_for_process_tree_exit(root, &descendants, TERMINATION_GRACE);
    let mut force_killed = false;
    for &pid in &descendants {
        if !is_pid_running(pid) {
            continue;
        }
        send_signal(pid, RawSignal::KILL, &mut force_killed, &mut first_error);
    }
    if is_pid_running(root) {
        send_signal(root, RawSignal::KILL, &mut force_killed, &mut first_error);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PidPair {
    pid: i32,
    parent: i32,
}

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

fn append_descendants(pairs: &[PidPair], parent: i32, descendants: &mut Vec<i32>) {
    for pair in pairs {
        if pair.parent != parent {
            continue;
        }
        append_descendants(pairs, pair.pid, descendants);
        descendants.push(pair.pid);
    }
}

fn process_id(pid: i32) -> Option<Pid> {
    if pid <= 0 {
        return None;
    }
    Pid::from_raw(pid)
}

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

fn wait_for_process_tree_exit(root: i32, descendants: &[i32], grace: Duration) {
    let started = Instant::now();
    while started.elapsed() < grace {
        if !any_tree_member_running(root, descendants) {
            return;
        }
        std::thread::sleep(TREE_POLL_INTERVAL);
    }
}

fn any_tree_member_running(root: i32, descendants: &[i32]) -> bool {
    is_pid_running(root) || descendants.iter().any(|&pid| is_pid_running(pid))
}

fn is_pid_running(pid: i32) -> bool {
    let Some(raw) = process_id(pid) else {
        return false;
    };
    !matches!(test_kill_process(raw), Err(Errno::SRCH))
}

fn run_capture(command: &mut Command) -> Result<String, BackgroundProcessError> {
    let output = command
        .stdin(std::process::Stdio::null())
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
