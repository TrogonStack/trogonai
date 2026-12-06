//! A lease's process limit where no cgroup enforces it.
//!
//! `RLIMIT_NPROC` counts every task of the user in the user namespace of the
//! process it is set on. Set before Bubblewrap starts, that is every task the
//! worker's user runs on the host, so a host with more tasks than the limit
//! cannot start a sandbox at all. Set on the sandbox after Bubblewrap has
//! made its user namespace, it counts the sandbox's own tasks only.
//!
//! Bubblewrap reports the sandbox's first process and holds it before the
//! payload runs, the limit is set on that process, and then it is let go.

use std::io::{self, Write};
use std::os::fd::{AsRawFd, OwnedFd};

use nix::fcntl::OFlag;
use nix::libc;
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio::net::unix::pipe;

pub(super) struct ProcessGate {
    limit: u64,
    info: Channel,
    block: Channel,
}

struct Channel {
    read: OwnedFd,
    write: OwnedFd,
}

impl Channel {
    fn open() -> io::Result<Self> {
        let (read, write) = nix::unistd::pipe2(OFlag::O_CLOEXEC)?;
        Ok(Self { read, write })
    }
}

#[derive(Deserialize)]
struct SandboxInfo {
    #[serde(rename = "child-pid")]
    child_pid: libc::pid_t,
}

impl ProcessGate {
    pub(super) fn open(limit: u64) -> io::Result<Self> {
        Ok(Self {
            limit,
            info: Channel::open()?,
            block: Channel::open()?,
        })
    }

    pub(super) fn args(&self) -> [String; 4] {
        [
            "--info-fd".to_string(),
            self.info.write.as_raw_fd().to_string(),
            "--block-fd".to_string(),
            self.block.read.as_raw_fd().to_string(),
        ]
    }

    pub(super) fn inherited_fds(&self) -> [i32; 2] {
        [self.info.write.as_raw_fd(), self.block.read.as_raw_fd()]
    }

    /// Sets the limit on the sandbox Bubblewrap is holding and lets it run.
    /// On an error the sandbox is still held, so the caller must end
    /// Bubblewrap: dropping the gate lets a held sandbox go.
    pub(super) async fn release(self) -> io::Result<()> {
        let Self { limit, info, block } = self;
        // The worker's copies of Bubblewrap's ends, so a Bubblewrap that
        // ends early closes the report instead of leaving the read waiting.
        drop(info.write);
        drop(block.read);

        // Bubblewrap's report is one JSON object. The sandbox it holds may
        // keep the report open, so the read ends at the object, not at the
        // end of the stream.
        let mut report = Vec::new();
        let mut reader = pipe::Receiver::from_owned_fd(info.read)?;
        let sandbox: SandboxInfo = loop {
            if reader.read_buf(&mut report).await? == 0 {
                // Bubblewrap ended before it made a sandbox, and its exit
                // status says why.
                return Ok(());
            }
            if let Ok(sandbox) = serde_json::from_slice(&report) {
                break sandbox;
            }
        };
        let limit = libc::rlimit {
            rlim_cur: limit as libc::rlim_t,
            rlim_max: limit as libc::rlim_t,
        };
        if unsafe { libc::prlimit(sandbox.child_pid, libc::RLIMIT_NPROC, &limit, std::ptr::null_mut()) } == -1 {
            return Err(io::Error::last_os_error());
        }
        std::fs::File::from(block.write).write_all(&[0])
    }
}

#[cfg(test)]
mod tests;
