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
//! The server names itself to the helper. This process only learns a server's
//! id once the server is running, and killed before it passed the id on it
//! would leave a server the helper never heard of. So the forked child writes
//! its own id into the pipe before it becomes the server. The child holds the
//! pipe open until then, so the pipe cannot close before the helper has read
//! the id, however early this process dies. This process then confirms the
//! server, or takes the id back when the program could not be run.
//!
//! The two seconds before the `SIGKILL` are short enough that a group which
//! ended in them would have to have its id handed out again to somebody else,
//! which takes the system starting a process for every other id in that time.

use std::io::Write;
use std::os::fd::{AsRawFd as _, BorrowedFd};
use std::os::unix::process::CommandExt as _;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Mutex;

use nix::sys::signal::{SigHandler, Signal, signal};

mod constants;
use constants::{ANNOUNCEMENT_BYTES, SCRIPT};

/// Whether the helper has been tried, and the way to it if it is there.
enum Helper {
    NotStarted,
    Gone,
    Listening { child: Child, input: ChildStdin },
}

static HELPER: Mutex<Helper> = Mutex::new(Helper::NotStarted);

/// Starts a server that leads its own group, known to the helper before it can
/// run. `spawn` starts the command it is given and nothing else.
///
/// The helper stays locked until the server runs: the child writes to the
/// pipe by its descriptor number, which must not be closed and handed out
/// again, and the helper keeps one unconfirmed server at a time.
pub(crate) fn watched<E>(os: Command, spawn: impl FnOnce(Command) -> Result<Child, E>) -> Result<Child, E> {
    let Ok(mut helper) = HELPER.lock() else {
        return spawn(os);
    };
    if matches!(*helper, Helper::NotStarted) {
        *helper = start();
    }
    let Helper::Listening { input, .. } = &mut *helper else {
        return spawn(os);
    };
    let (spawned, told) = spawn_told(input, os, spawn);
    if told.is_err() {
        give_up(&mut helper);
    }
    spawned
}

/// Records that the group led by `leader` was reaped.
pub(crate) fn reaped(leader: u32) {
    let Ok(mut helper) = HELPER.lock() else {
        return;
    };
    if let Helper::Listening { input, .. } = &mut *helper
        && tell(input, format_args!("-{leader}")).is_err()
    {
        give_up(&mut helper);
    }
}

/// Spawns `os` with its child announcing itself on `input`, then says there
/// whether it became the server. Also returns whether that could be said.
fn spawn_told<E>(
    input: &mut ChildStdin,
    mut os: Command,
    spawn: impl FnOnce(Command) -> Result<Child, E>,
) -> (Result<Child, E>, std::io::Result<()>) {
    announce_before_exec(&mut os, input);
    let spawned = spawn(os);
    #[cfg(test)]
    if let Some(hold) = BEFORE_CONFIRMING.take() {
        hold();
    }
    let told = match &spawned {
        Ok(child) => tell(input, format_args!("+{}", child.id())),
        Err(_) => tell(input, format_args!("!")),
    };
    (spawned, told)
}

/// Makes the child `os` forks write its own id into `input` before it execs.
///
/// `input` must stay open until `os` is spawned.
fn announce_before_exec(os: &mut Command, input: &ChildStdin) {
    let input = input.as_raw_fd();
    #[allow(
        unsafe_code,
        reason = "only the forked child can name itself before the server runs, and std has no safe hook there"
    )]
    // SAFETY: the hook runs in the forked child between `fork` and `exec`,
    // where only async-signal-safe work is allowed. It calls `getpid`,
    // `signal` and `write`, and formats an integer into a buffer on the
    // stack, none of which allocates or takes a lock. The caller keeps
    // `input` open until the spawn is over, and the child has its own copy.
    unsafe {
        os.pre_exec(move || {
            announce(BorrowedFd::borrow_raw(input));
            Ok(())
        });
    }
}

/// Writes this process's id into `input` as a server still to be confirmed.
///
/// A helper that is gone or not reading does not stop the server: the host
/// finds that out when it confirms.
#[allow(unsafe_code, reason = "changing a signal's disposition is unsafe in nix")]
fn announce(input: BorrowedFd<'_>) {
    let mut line = [0_u8; ANNOUNCEMENT_BYTES];
    let mut rest = line.as_mut_slice();
    if writeln!(rest, "={}", std::process::id()).is_err() {
        return;
    }
    let unused = rest.len();
    // std has put SIGPIPE back to ending the process by now, so a helper that
    // is gone would end the server before it started.
    // SAFETY: neither disposition set here runs a handler.
    let Ok(before) = (unsafe { signal(Signal::SIGPIPE, SigHandler::SigIgn) }) else {
        return;
    };
    let _ = rustix::io::write(input, &line[..ANNOUNCEMENT_BYTES - unused]);
    // SAFETY: this puts back the disposition the process had.
    let _ = unsafe { signal(Signal::SIGPIPE, before) };
}

fn tell(input: &mut ChildStdin, message: std::fmt::Arguments<'_>) -> std::io::Result<()> {
    // One write, so a line never mixes with the one a child is writing.
    input.write_all(format!("{message}\n").as_bytes())
}

/// Stops a helper that cannot be told, so it never acts on a list that is out
/// of date.
fn give_up(helper: &mut Helper) {
    if let Helper::Listening { child, .. } = helper {
        let _ = child.kill();
        let _ = child.wait();
    }
    *helper = Helper::Gone;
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

#[cfg(test)]
thread_local! {
    /// Called once the server runs and before the host confirms it.
    pub(crate) static BEFORE_CONFIRMING: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const {
        std::cell::RefCell::new(None)
    };
}

#[cfg(test)]
mod tests;
