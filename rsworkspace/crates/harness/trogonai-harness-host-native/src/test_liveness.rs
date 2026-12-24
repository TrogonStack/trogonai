//! Whether a process a test started has stopped running.
//!
//! A killed process stays a zombie until its parent reaps it, and both
//! `kill(pid, 0)` and a process-instance token still see a zombie. A process
//! a test watches is often orphaned before it is killed, so its parent is
//! whatever reaps orphans: PID 1 or a subreaper. Some container inits only
//! reap every couple of seconds (one measured 1.2 to 1.9 s), longer than the
//! bounds these tests wait. These helpers read `/proc` (or `ps`) directly,
//! independently of the lineage code under test.

use std::process::Command;

use rustix::io::Errno;

/// Whether `pid` is a zombie right now.
#[cfg(target_os = "linux")]
pub(crate) fn is_zombie(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rfind(')')
            .and_then(|paren| stat[paren + 1..].split_whitespace().next())
            == Some("Z")
    })
}

/// Whether `pid` is a zombie right now.
#[cfg(not(target_os = "linux"))]
pub(crate) fn is_zombie(pid: i32) -> bool {
    Command::new("/bin/ps")
        .args(["-o", "state=", "-p", &pid.to_string()])
        .output()
        .is_ok_and(|output| output.status.success() && String::from_utf8_lossy(&output.stdout).trim().starts_with('Z'))
}

/// The parent of `pid` right now.
#[cfg(target_os = "linux")]
fn parent_of(pid: i32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let paren = stat.rfind(')')?;
    stat[paren + 1..].split_whitespace().nth(1)?.parse().ok()
}

/// The parent of `pid` right now.
#[cfg(not(target_os = "linux"))]
fn parent_of(pid: i32) -> Option<u32> {
    let output = Command::new("/bin/ps")
        .args(["-o", "ppid=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

/// The state and parent of `pid`, for the message of a test that expected it
/// to be gone: they tell a process still running from a zombie, and name the
/// process that was to reap it.
pub(crate) fn describe(pid: i32) -> String {
    #[cfg(target_os = "linux")]
    let seen = std::fs::read_to_string(format!("/proc/{pid}/stat"));
    #[cfg(not(target_os = "linux"))]
    let seen = Command::new("/bin/ps")
        .args(["-o", "pid=,comm=,state=,ppid=", "-p", &pid.to_string()])
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned());
    seen.map_or_else(|error| format!("{pid}: {error}"), |line| line.trim().to_owned())
}

/// Whether the process at `pid` has stopped running, as far as a test can
/// judge.
///
/// A zombie whose parent is something other than this test process is
/// already dead, and nothing the code under test owns could reap it, so it
/// counts as ended. A zombie whose parent is this test process does not:
/// reaping it was this process's job.
pub(crate) fn ended_or_awaiting_another_reaper(pid: i32) -> bool {
    match rustix::process::Pid::from_raw(pid).map(rustix::process::test_kill_process) {
        None | Some(Err(Errno::SRCH)) => return true,
        Some(_) => {}
    }
    is_zombie(pid) && parent_of(pid).is_some_and(|parent| parent != std::process::id())
}

#[cfg(test)]
mod tests;
