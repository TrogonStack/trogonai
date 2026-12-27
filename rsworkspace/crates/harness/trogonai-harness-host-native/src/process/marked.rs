//! Ending what a command started and let go of.
//!
//! A command's process group ends with the command, but a process that moved to
//! a session of its own has left the group, and once its parent has exited
//! nothing the platform keeps leads from it back to the command. What does is
//! the environment it inherited: a command that must leave nothing running is
//! given a variable no other command has, and whatever carries it is the
//! command's.
//!
//! Finding is not perfect. A process that replaced its environment is found
//! only while the process that started it is still there, and macOS does not
//! show the environment of the programs it protects itself, so one of those is
//! found only that way too.

use std::collections::HashSet;
use std::process::Command as OsCommand;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rustix::process::{Pid, Signal, getpid, kill_process};
use trogon_std::env::{ReadEnv as _, SystemEnv};
use trogonai_harness_host::DetachedProcesses;

use super::constants::{COMMAND_MARK, MARK_SEPARATOR, MARKED_SWEEPS};

/// The mark one command's processes carry.
#[derive(Debug, Clone)]
pub(super) struct CommandMark(String);

/// One running process: itself, who started it, and whether it carries the mark.
struct Seen {
    pid: i32,
    parent: i32,
    marked: bool,
}

impl CommandMark {
    /// A mark for a command that ends what it started, or nothing for one that
    /// leaves it.
    pub(super) fn wanted(detached: DetachedProcesses) -> Option<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if detached == DetachedProcesses::Kept {
            return None;
        }
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        Some(Self(format!(
            "c{}-{nanos}-{}",
            getpid().as_raw_nonzero(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )))
    }

    /// Gives `os` the mark, beside the one this process may itself carry.
    pub(super) fn put_on(&self, os: &mut OsCommand) {
        let value = match SystemEnv.var(COMMAND_MARK) {
            Ok(outer) if !outer.is_empty() => format!("{outer}{MARK_SEPARATOR}{}", self.0),
            _ => self.0.clone(),
        };
        os.env(COMMAND_MARK, value);
    }

    /// Kills every process that carries the mark, and everything those started,
    /// until none is found.
    pub(super) fn end_all(&self) {
        for _ in 0..MARKED_SWEEPS {
            let found = owned(&running(&self.0), getpid().as_raw_nonzero().get());
            if found.is_empty() {
                return;
            }
            for pid in found {
                if let Some(pid) = Pid::from_raw(pid) {
                    let _ = kill_process(pid, Signal::KILL);
                }
            }
        }
    }
}

/// The marked processes of `table` and everything under them, except `own`.
fn owned(table: &[Seen], own: i32) -> Vec<i32> {
    let mut found: HashSet<i32> = table.iter().filter(|seen| seen.marked).map(|seen| seen.pid).collect();
    loop {
        let before = found.len();
        for seen in table {
            if found.contains(&seen.parent) {
                found.insert(seen.pid);
            }
        }
        if found.len() == before {
            break;
        }
    }
    found.remove(&own);
    found.into_iter().collect()
}

#[cfg(target_os = "linux")]
fn running(mark: &str) -> Vec<Seen> {
    let Ok(directory) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    directory
        .flatten()
        .filter_map(|entry| {
            let pid: i32 = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            // The program name is in parentheses and may hold spaces itself.
            let mut fields = stat[stat.rfind(')')? + 1..].split_whitespace();
            if fields.next()? == "Z" {
                return None;
            }
            let parent = fields.next()?.parse().ok()?;
            let environment = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
            Some(Seen {
                pid,
                parent,
                marked: holds(&environment, mark),
            })
        })
        .collect()
}

#[cfg(not(target_os = "linux"))]
fn running(mark: &str) -> Vec<Seen> {
    // `-E` shows the environment after the command line, `-x` the processes
    // with no terminal, which a detached one is.
    let Ok(output) = OsCommand::new("/bin/ps")
        .args(["-xEww", "-o", "pid=,ppid=,state=,command="])
        .output()
    else {
        return Vec::new();
    };
    output
        .stdout
        .split(|byte| *byte == b'\n')
        .filter_map(|line| {
            let text = String::from_utf8_lossy(line);
            let mut columns = text.split_whitespace();
            let pid = columns.next()?.parse().ok()?;
            let parent = columns.next()?.parse().ok()?;
            if columns.next()?.starts_with('Z') {
                return None;
            }
            Some(Seen {
                pid,
                parent,
                marked: holds(line, mark),
            })
        })
        .collect()
}

fn holds(bytes: &[u8], mark: &str) -> bool {
    bytes.windows(mark.len()).any(|window| window == mark.as_bytes())
}
