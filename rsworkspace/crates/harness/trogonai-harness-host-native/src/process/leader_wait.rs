//! Waiting on a running command without waking to ask whether it is done.
//!
//! A command with a deadline or a way to be stopped cannot just block until it exits, because
//! the deadline or the stop has to be noticed too. Where the platform hands out a descriptor that
//! turns readable when a process exits, the wait sleeps in `poll` on that descriptor, the run's
//! stop socket and the time left, and wakes only when one of them has something to say. Where
//! it does not, the wait falls back to sleeping a short interval between checks.

use std::os::unix::net::UnixStream;
use std::process::Child;
use std::thread;
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fd::OwnedFd;

/// What a waiting run sleeps on until its leader may have exited.
pub(super) struct LeaderWait {
    /// Readable once the leader exits, where the platform offers that.
    exit: Option<OwnedFd>,
}

impl LeaderWait {
    /// Watches `child`'s exit, if the platform can.
    ///
    /// The leader must not be reaped yet, so its pid still names it.
    pub(super) fn watch(child: &Child) -> Self {
        Self { exit: exit_fd(child) }
    }

    /// Sleeps until the leader may have exited, `stop` turns readable, or `left` passes,
    /// whichever comes first.
    ///
    /// It can return early, so the caller checks again what woke it. Without an exit to watch,
    /// it sleeps at most `fallback`.
    pub(super) fn pause(&self, stop: Option<&UnixStream>, left: Option<Duration>, fallback: Duration) {
        let Some(exit) = &self.exit else {
            thread::sleep(left.map_or(fallback, |left| left.min(fallback)));
            return;
        };
        // A time too long to spell as a timespec is checked again after `fallback` instead.
        let timeout = left.and_then(|left| Timespec::try_from(left).or_else(|_| Timespec::try_from(fallback)).ok());
        let mut watched = [PollFd::new(exit, PollFlags::IN), PollFd::new(exit, PollFlags::IN)];
        let count = match stop {
            Some(stop) => {
                watched[1] = PollFd::new(stop, PollFlags::IN);
                2
            }
            None => 1,
        };
        // An interrupted or failed poll returns early, which the caller tolerates.
        let _ = poll(&mut watched[..count], timeout.as_ref());
    }
}

#[cfg(target_os = "linux")]
fn exit_fd(child: &Child) -> Option<OwnedFd> {
    let pid = i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw)?;
    // Kernels before 5.3 have no pidfd; those runs fall back to sleeping between checks.
    rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty()).ok()
}

/// Other platforms watch exits through `kqueue`, whose registration call is unsafe in rustix,
/// and this crate forbids unsafe code.
#[cfg(not(target_os = "linux"))]
const fn exit_fd(_child: &Child) -> Option<OwnedFd> {
    None
}

#[cfg(test)]
mod tests;
