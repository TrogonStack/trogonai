//! Stopping what is left of the stdio servers once this process is gone.
//!
//! A server is stopped by closing its input and by signalling its group, and
//! both are things this process does while it is alive. A process that is
//! killed or crashes does neither, and a server that ignores `SIGTERM` and a
//! closed input would outlive it. A small helper, started before the first
//! server, is told over a pipe which groups start and which are reaped. When
//! the pipe closes the helper sends the groups it still lists `SIGTERM` and,
//! two seconds later, `SIGKILL`.
//!
//! The window is short enough that a group which ended in it would have to
//! have its id handed out again to somebody else before the `SIGKILL`, which
//! takes the system starting a process for every other id in two seconds.

use std::io::Write;
#[cfg(unix)]
use std::os::unix::process::CommandExt as _;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Mutex;

mod constants;
use constants::SCRIPT;

/// Whether the helper has been tried, and the way to it if it is there.
enum Helper {
    NotStarted,
    Gone,
    Listening { child: Child, input: ChildStdin },
}

static HELPER: Mutex<Helper> = Mutex::new(Helper::NotStarted);

/// Starts the helper, if it is not running, so it is there before a server is.
pub(crate) fn prepare() {
    if let Ok(mut helper) = HELPER.lock()
        && matches!(*helper, Helper::NotStarted)
    {
        *helper = start();
    }
}

/// Records that the group led by `leader` started.
pub(crate) fn started(leader: u32) {
    tell('+', leader);
}

/// Records that the group led by `leader` was reaped.
pub(crate) fn reaped(leader: u32) {
    tell('-', leader);
}

fn tell(sign: char, leader: u32) {
    let Ok(mut helper) = HELPER.lock() else {
        return;
    };
    if matches!(*helper, Helper::NotStarted) {
        *helper = start();
    }
    let Helper::Listening { child, input } = &mut *helper else {
        return;
    };
    // A helper that cannot be told is stopped, so it never acts on a list that
    // is out of date.
    if input.write_all(format!("{sign}{leader}\n").as_bytes()).is_err() {
        let _ = child.kill();
        let _ = child.wait();
        *helper = Helper::Gone;
    }
}

fn start() -> Helper {
    // A group of its own, so the terminal's interrupt does not reach it.
    let Ok(mut child) = Command::new("/bin/sh")
        .args(["-c", SCRIPT])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
    else {
        return Helper::Gone;
    };
    let Some(input) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Helper::Gone;
    };
    // A write never waits on it.
    if rustix::fs::fcntl_setfl(&input, rustix::fs::OFlags::NONBLOCK).is_err() {
        let _ = child.kill();
        let _ = child.wait();
        return Helper::Gone;
    }
    Helper::Listening { child, input }
}
