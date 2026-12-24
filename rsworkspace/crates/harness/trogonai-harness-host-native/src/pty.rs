//! A pseudo-terminal, the operating-system half of a terminal session.
//!
//! [`lead_session_on_pty`] is this module's only `unsafe`: see its `SAFETY` comment for why.

use std::os::unix::process::CommandExt as _;
use std::process::Command as OsCommand;

use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{self, Mode, OFlags};
use rustix::io::{self, Errno, FdFlags};
use rustix::pty::{self, OpenptFlags};
use rustix::termios::{self, LocalModes, OptionalActions, SpecialCodeIndex, Winsize};
#[cfg(test)]
use trogonai_harness_host::Command;
use trogonai_harness_host::terminal_session::TerminalSize;

mod constants;
use constants::NONBLOCKING_WRITE_RETRY;
pub use constants::PRIVATE_FILE_MODE;
#[cfg(target_os = "macos")]
pub use constants::{IOCTL_SET_CONTROLLING_TERMINAL, IOCTL_SET_WINDOW_SIZE};
#[cfg(all(target_os = "linux", not(target_os = "macos")))]
pub use constants::{IOCTL_SET_CONTROLLING_TERMINAL, IOCTL_SET_WINDOW_SIZE};
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub use constants::{IOCTL_SET_CONTROLLING_TERMINAL, IOCTL_SET_WINDOW_SIZE};

/// Which half of [`lead_session_with_terminal`] the kernel refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LeadSessionError {
    /// `setsid` failed.
    Session(Errno),
    /// The `TIOCSCTTY` ioctl failed.
    ControllingTerminal(Errno),
}

impl From<LeadSessionError> for std::io::Error {
    fn from(error: LeadSessionError) -> Self {
        match error {
            LeadSessionError::Session(errno) | LeadSessionError::ControllingTerminal(errno) => errno.into(),
        }
    }
}

/// Makes this process the leader of a new session whose controlling terminal
/// is `terminal`.
///
/// Two raw system calls, with no allocation and no lock, so it is also safe to
/// call between `fork` and `exec`.
pub(crate) fn lead_session_with_terminal(terminal: impl AsFd) -> Result<(), LeadSessionError> {
    rustix::process::setsid().map_err(LeadSessionError::Session)?;
    rustix::process::ioctl_tiocsctty(terminal).map_err(LeadSessionError::ControllingTerminal)
}

/// Starts `os` as the leader of a new session whose controlling terminal is
/// the terminal already wired to its standard input, as a terminal emulator
/// starts its shell. Without it `open("/dev/tty")` fails with `ENXIO` and the
/// line discipline has no foreground process group to send `^C`, `^Z` or
/// `^\` to.
///
/// The new session is also a new process group whose id is the child's pid,
/// so signals aimed at that group still reach the whole command. Do not also
/// ask `os` for a process group: `std` would make the child a group leader
/// first, and `setsid` refuses a group leader with `EPERM`.
pub(crate) fn lead_session_on_pty(os: &mut OsCommand) {
    #[allow(
        unsafe_code,
        reason = "std offers no stable way to make a child a session leader with a controlling terminal"
    )]
    // SAFETY: the hook runs in the forked child between `fork` and `exec`,
    // where only async-signal-safe work is allowed. `lead_session_with_terminal`
    // makes two raw system calls, `setsid` and `ioctl(TIOCSCTTY)`, through
    // rustix, which neither allocates nor takes a lock, and turning its errno
    // into an `io::Error` does not allocate either. `std::io::stdin` is not
    // used because its first call allocates a buffer.
    unsafe {
        os.pre_exec(|| {
            // Descriptor 0 stays open for the rest of the hook: `std` has
            // already pointed it at the pty slave.
            lead_session_with_terminal(rustix::fd::BorrowedFd::borrow_raw(0))?;
            Ok(())
        });
    }
}

/// A pseudo-terminal, master and slave both open.
#[derive(Debug)]
pub struct Pty {
    /// The side a caller reads the command's output from and writes input to.
    pub master: OwnedFd,
    /// The side the command itself runs against as its controlling terminal.
    pub slave: OwnedFd,
}

/// Why a pseudo-terminal could not be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PtyError {
    /// This host has no terminal support to open a pty against.
    #[error("this host cannot open a terminal session")]
    Unsupported,
    /// The host could open a pty and did not.
    #[error("no pseudo-terminal was available to open")]
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PtyOpenStage {
    Openpt,
    MasterCloseOnExec,
    MasterNonblocking,
    Grantpt,
    Unlockpt,
    SlaveName,
    SlaveOpen,
}

impl std::fmt::Display for PtyOpenStage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Openpt => "openpt",
            Self::MasterCloseOnExec => "master-cloexec",
            Self::MasterNonblocking => "master-nonblock",
            Self::Grantpt => "grantpt",
            Self::Unlockpt => "unlockpt",
            Self::SlaveName => "ptsname",
            Self::SlaveOpen => "slave-open",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum PtyOpenError {
    #[error("{}", PtyError::Unsupported)]
    Unsupported,
    #[error("{} (stage={stage} errno={} os_errno={os_errno:?})", PtyError::Unavailable, .returned.raw_os_error())]
    Unavailable {
        stage: PtyOpenStage,
        #[source]
        returned: Errno,
        // Direct syscalls may leave libc's errno unchanged, so retain it separately.
        os_errno: Option<i32>,
    },
}

/// Opens a pseudo-terminal, granted and unlocked, ready for a command.
pub fn open_pty() -> Result<Pty, PtyError> {
    open_pty_detailed().map_err(|error| match error {
        PtyOpenError::Unsupported => PtyError::Unsupported,
        PtyOpenError::Unavailable { .. } => PtyError::Unavailable,
    })
}

pub(crate) fn open_pty_detailed() -> Result<Pty, PtyOpenError> {
    if !terminal_hosting_is_supported() {
        return Err(PtyOpenError::Unsupported);
    }
    let master = pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).map_err(|returned| {
        let os_errno = std::io::Error::last_os_error().raw_os_error();
        PtyOpenError::Unavailable {
            stage: PtyOpenStage::Openpt,
            returned,
            os_errno,
        }
    })?;
    io::fcntl_setfd(&master, FdFlags::CLOEXEC).map_err(|returned| {
        let os_errno = std::io::Error::last_os_error().raw_os_error();
        PtyOpenError::Unavailable {
            stage: PtyOpenStage::MasterCloseOnExec,
            returned,
            os_errno,
        }
    })?;
    fs::fcntl_setfl(&master, OFlags::NONBLOCK).map_err(|returned| {
        let os_errno = std::io::Error::last_os_error().raw_os_error();
        PtyOpenError::Unavailable {
            stage: PtyOpenStage::MasterNonblocking,
            returned,
            os_errno,
        }
    })?;
    pty::grantpt(&master).map_err(|returned| {
        let os_errno = std::io::Error::last_os_error().raw_os_error();
        PtyOpenError::Unavailable {
            stage: PtyOpenStage::Grantpt,
            returned,
            os_errno,
        }
    })?;
    pty::unlockpt(&master).map_err(|returned| {
        let os_errno = std::io::Error::last_os_error().raw_os_error();
        PtyOpenError::Unavailable {
            stage: PtyOpenStage::Unlockpt,
            returned,
            os_errno,
        }
    })?;
    let slave_name = pty::ptsname(&master, Vec::new()).map_err(|returned| {
        let os_errno = std::io::Error::last_os_error().raw_os_error();
        PtyOpenError::Unavailable {
            stage: PtyOpenStage::SlaveName,
            returned,
            os_errno,
        }
    })?;
    let slave = fs::open(
        &*slave_name,
        OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|returned| {
        let os_errno = std::io::Error::last_os_error().raw_os_error();
        PtyOpenError::Unavailable {
            stage: PtyOpenStage::SlaveOpen,
            returned,
            os_errno,
        }
    })?;
    Ok(Pty { master, slave })
}

/// Whether this host can back a terminal session at all.
fn terminal_hosting_is_supported() -> bool {
    trogonai_harness_host::TerminalSupport::for_operating_system(
        trogonai_harness_host::Target::current().operating_system(),
    )
    .is_supported()
}

/// Resizes the terminal a descriptor is attached to.
pub fn resize_fd(fd: impl AsFd, size: TerminalSize) -> io::Result<()> {
    termios::tcsetwinsize(
        fd,
        Winsize {
            ws_row: size.rows,
            ws_col: size.columns,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )
}

/// Turns local echo on or off for a descriptor.
pub fn set_echo(fd: impl AsFd, enabled: bool) -> io::Result<()> {
    let fd = fd.as_fd();
    let mut attributes = termios::tcgetattr(fd)?;
    attributes.local_modes.set(LocalModes::ECHO, enabled);
    termios::tcsetattr(fd, OptionalActions::Now, &attributes)
}

/// Closes a descriptor.
pub fn close_fd(fd: OwnedFd) {
    drop(fd);
}

/// Why a full read could not be completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ReadExactError {
    /// The descriptor reported nothing left to read before `buffer` was full.
    #[error("the descriptor ended before every byte was read")]
    EndOfStream,
    /// The read itself failed.
    #[error(transparent)]
    Io(#[from] Errno),
}

/// Reads until `buffer` is full or the descriptor has nothing left to give.
pub fn read_exact_fd(fd: impl AsFd, buffer: &mut [u8]) -> Result<(), ReadExactError> {
    let fd = fd.as_fd();
    let mut offset = 0;
    while offset < buffer.len() {
        match io::read(fd, &mut buffer[offset..]) {
            Ok(0) => return Err(ReadExactError::EndOfStream),
            Ok(count) => offset += count,
            Err(Errno::INTR) => continue,
            Err(errno) => return Err(ReadExactError::Io(errno)),
        }
    }
    Ok(())
}

/// Writes every byte of `bytes`, retrying a short write until it is done.
pub fn write_all_fd(fd: impl AsFd, bytes: &[u8], nonblocking: bool) -> io::Result<()> {
    let fd = fd.as_fd();
    let mut offset = 0;
    while offset < bytes.len() {
        match io::write(fd, &bytes[offset..]) {
            Ok(count) => offset += count,
            Err(Errno::INTR) => continue,
            Err(errno) if nonblocking && (errno == Errno::AGAIN || errno == Errno::WOULDBLOCK) => {
                std::thread::sleep(NONBLOCKING_WRITE_RETRY);
            }
            Err(errno) => return Err(errno),
        }
    }
    Ok(())
}

/// Delivers the terminal's configured end-of-input character.
pub fn write_eof(fd: impl AsFd) -> io::Result<()> {
    let fd = fd.as_fd();
    let attributes = termios::tcgetattr(fd)?;
    let eof = attributes.special_codes[SpecialCodeIndex::VEOF];
    write_all_fd(fd, &[eof], true)
}

/// This is the one thing `launchNative` needs that nothing in this module gave it yet.
///
/// Test-only for now: [`crate::terminal_session::NativeTerminalSessions`] spawns directly rather than through this two-hop shape (see that module's doc comment), so the only callers today are this module's own test and [`crate::launcher_tail`]'s.
#[cfg(test)]
pub(crate) struct PipedChild {
    /// The spawned process.
    pub(crate) child: std::process::Child,
    /// Its standard input, split out of `child` the way `launchNative` splits
    /// `child.stdin` out to write its launcher config and release byte.
    pub(crate) stdin: std::process::ChildStdin,
    /// Its standard error, split out the way `launchNative` splits
    /// `child.stderr` out as `self.control_file`.
    pub(crate) stderr: std::process::ChildStderr,
}

/// Spawns `command` with `slave` as its standard output and this process's
/// own end of two new pipes as its standard input and standard error.
///
/// # Errors
///
/// Returns [`trogonai_harness_host::process::ProcessError`] on the same terms as
/// [`crate::process::started`]: the program could not be found, or could not
/// be launched.
#[cfg(test)]
pub(crate) fn spawn_piped(
    command: &Command,
    slave: OwnedFd,
) -> Result<PipedChild, trogonai_harness_host::process::ProcessError> {
    let mut os = crate::process::program(command)?;
    os.stdin(std::process::Stdio::piped());
    os.stdout(std::process::Stdio::from(slave));
    os.stderr(std::process::Stdio::piped());
    let mut child = crate::process::started(os, command)?;
    let stdin = child.stdin.take().expect("standard input was requested piped above");
    let stderr = child.stderr.take().expect("standard error was requested piped above");
    Ok(PipedChild { child, stdin, stderr })
}

/// Checks that a raw number could have come from `wait(2)`'s signal byte.
///
/// Nothing downstream of this crate reads the result as more than that same raw, bounds-checked number, so this returns it as one: a typed `rustix::process::Signal` cannot be built from an arbitrary raw value without `unsafe_code`, which this crate forbids.
#[must_use]
pub const fn signal_from_int(value: u32) -> Option<i32> {
    if value == 0 || value > 255 {
        None
    } else {
        Some(value as i32)
    }
}

#[cfg(test)]
mod tests;
