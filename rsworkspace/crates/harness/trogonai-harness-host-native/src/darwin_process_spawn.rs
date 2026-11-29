//! macOS `posix_spawn` with one borrowed descriptor duplicated high in the child.

use std::ffi::CString;

use nix::fcntl::OFlag;
use nix::spawn::{PosixSpawnAttr, PosixSpawnFileActions, PosixSpawnFlags, posix_spawnp};
use nix::sys::stat::Mode;
use nix::unistd::Pid;
use rustix::fd::{AsRawFd, OwnedFd};
use rustix::io::{self, FdFlags};
use rustix::pipe::pipe;
use trogon_std::env::{EnumerateEnv as _, SystemEnv};
use trogonai_harness_host::process::ProcessError;

mod constants;
pub use constants::PREFERRED_INHERITED_FD_TARGET;
use constants::{POSIX_SPAWN_CLOEXEC_DEFAULT, POSIX_SPAWN_START_SUSPENDED, STDERR_FILENO, STDIN_FILENO, STDOUT_FILENO};

/// Which descriptor in the child receives a borrowed parent handle.
///
/// When the source is already the preferred slot, the target moves one higher so
/// the child never shares the parent's number.
#[must_use]
pub fn inherited_fd_target(source: i32) -> i32 {
    if source == PREFERRED_INHERITED_FD_TARGET {
        PREFERRED_INHERITED_FD_TARGET + 1
    } else {
        PREFERRED_INHERITED_FD_TARGET
    }
}

/// How one of the child's standard streams is wired at spawn time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnStdio {
    /// The same descriptor this process uses.
    Inherit,
    /// A pipe whose other end is returned to the caller.
    Pipe,
    /// `/dev/null`.
    Null,
}

/// Arguments for [`spawn_inheriting_fd`].
pub struct InheritingSpawnOptions<'a> {
    /// Program and arguments; the first entry is what `exec` runs.
    pub argv: &'a [String],
    /// Standard input wiring for the child.
    pub stdin: SpawnStdio,
    /// Standard output wiring for the child.
    pub stdout: SpawnStdio,
    /// Standard error wiring for the child.
    pub stderr: SpawnStdio,
    /// When absent, the child sees this process's environment.
    pub env: Option<&'a [(String, String)]>,
    /// When set, the child joins or creates this process group.
    pub pgid: Option<Pid>,
    /// When true, the child is born stopped (`POSIX_SPAWN_START_SUSPENDED`).
    pub start_suspended: bool,
}

/// A child started through the Darwin inherited-fd spawn path.
pub struct InheritedSpawnChild {
    /// The new process id.
    pub pid: u32,
    /// Write end when [`SpawnStdio::Pipe`] was requested for stdin.
    pub stdin: Option<OwnedFd>,
    /// Read end when [`SpawnStdio::Pipe`] was requested for stdout.
    pub stdout: Option<OwnedFd>,
    /// Read end when [`SpawnStdio::Pipe`] was requested for stderr.
    pub stderr: Option<OwnedFd>,
}

/// Spawns through `posix_spawn` while duplicating `inherited_fd` to
/// [`inherited_fd_target`]. The caller keeps owning `inherited_fd`.
///
/// # Errors
///
/// Returns [`ProcessError::SpawnFailed`] on every platform except macOS, and
/// when the platform refuses the launch.
#[cfg(target_os = "macos")]
pub fn spawn_inheriting_fd(
    options: &InheritingSpawnOptions<'_>,
    inherited_fd: i32,
) -> Result<InheritedSpawnChild, ProcessError> {
    process_spawn_inheriting_fd(options, Some(inherited_fd))
}

/// macOS-only; other targets always refuse.
#[cfg(not(target_os = "macos"))]
pub fn spawn_inheriting_fd(
    _options: &InheritingSpawnOptions<'_>,
    _inherited_fd: i32,
) -> Result<InheritedSpawnChild, ProcessError> {
    Err(ProcessError::SpawnFailed("OperationUnsupported".to_owned()))
}

#[cfg(target_os = "macos")]
fn process_spawn_inheriting_fd(
    options: &InheritingSpawnOptions<'_>,
    inherited_fd: Option<i32>,
) -> Result<InheritedSpawnChild, ProcessError> {
    if options.argv.is_empty() {
        return Err(ProcessError::SpawnFailed("a command has to name a program".to_owned()));
    }

    let mut stdin_pipe = None;
    let mut stdout_pipe = None;
    let mut stderr_pipe = None;

    let mut actions = PosixSpawnFileActions::init().map_err(spawn_err)?;
    add_stdio(&mut actions, options.stdin, &mut stdin_pipe, STDIN_FILENO, true)?;
    add_stdio(&mut actions, options.stdout, &mut stdout_pipe, STDOUT_FILENO, false)?;
    add_stdio(&mut actions, options.stderr, &mut stderr_pipe, STDERR_FILENO, false)?;

    if let Some(fd) = inherited_fd {
        let target = inherited_fd_target(fd);
        actions.add_dup2(fd, target).map_err(spawn_err)?;
    }

    let mut attr = PosixSpawnAttr::init().map_err(spawn_err)?;
    let mut flags = PosixSpawnFlags::empty();
    flags.insert(PosixSpawnFlags::from_bits_truncate(POSIX_SPAWN_CLOEXEC_DEFAULT));
    if options.start_suspended {
        flags.insert(PosixSpawnFlags::from_bits_truncate(POSIX_SPAWN_START_SUSPENDED));
    }
    if let Some(pgid) = options.pgid {
        flags.insert(PosixSpawnFlags::POSIX_SPAWN_SETPGROUP);
        attr.set_pgroup(pgid).map_err(spawn_err)?;
    }
    attr.set_flags(flags).map_err(spawn_err)?;

    let program = CString::new(options.argv[0].as_bytes())
        .map_err(|_| ProcessError::SpawnFailed("program name contains an interior nul".to_owned()))?;
    let c_argv = c_strings(options.argv)?;
    let c_env = environment(options.env)?;
    let pid = posix_spawnp(&program, &actions, &attr, &c_argv, &c_env).map_err(spawn_err)?;

    Ok(InheritedSpawnChild {
        pid: u32::try_from(pid.as_raw()).unwrap_or(0),
        stdin: stdin_pipe.map(|(_, write)| write),
        stdout: stdout_pipe.map(|(read, _)| read),
        stderr: stderr_pipe.map(|(read, _)| read),
    })
}

#[cfg(target_os = "macos")]
fn add_stdio(
    actions: &mut PosixSpawnFileActions,
    mode: SpawnStdio,
    stored: &mut Option<(OwnedFd, OwnedFd)>,
    target: i32,
    input: bool,
) -> Result<(), ProcessError> {
    match mode {
        SpawnStdio::Inherit => {
            actions.add_dup2(target, target).map_err(spawn_err)?;
        }
        SpawnStdio::Null => {
            let open_flags = if input { OFlag::O_RDONLY } else { OFlag::O_WRONLY };
            actions
                .add_open(target, "/dev/null", open_flags, Mode::empty())
                .map_err(spawn_err)?;
        }
        SpawnStdio::Pipe => {
            let (read, write) = cloexec_pipe()?;
            let child_fd = if input { read.as_raw_fd() } else { write.as_raw_fd() };
            actions.add_dup2(child_fd, target).map_err(spawn_err)?;
            *stored = Some((read, write));
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn cloexec_pipe() -> Result<(OwnedFd, OwnedFd), ProcessError> {
    let (read, write) = pipe().map_err(io_err)?;
    io::fcntl_setfd(&read, FdFlags::CLOEXEC).map_err(io_err)?;
    io::fcntl_setfd(&write, FdFlags::CLOEXEC).map_err(io_err)?;
    Ok((read, write))
}

#[cfg(target_os = "macos")]
fn c_strings(argv: &[String]) -> Result<Vec<CString>, ProcessError> {
    argv.iter()
        .map(|arg| {
            CString::new(arg.as_bytes())
                .map_err(|_| ProcessError::SpawnFailed("argument contains an interior nul".to_owned()))
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn environment(pairs: Option<&[(String, String)]>) -> Result<Vec<CString>, ProcessError> {
    let vars: Vec<(String, String)> = match pairs {
        Some(list) => list.to_vec(),
        None => SystemEnv.vars(),
    };
    let mut block: Vec<CString> = vars
        .into_iter()
        .map(|(key, value)| {
            CString::new(format!("{key}={value}"))
                .map_err(|_| ProcessError::SpawnFailed("environment entry contains an interior nul".to_owned()))
        })
        .collect::<Result<_, _>>()?;
    block.sort_by(|left, right| left.to_bytes().cmp(right.to_bytes()));
    Ok(block)
}

#[cfg(target_os = "macos")]
fn spawn_err(error: nix::errno::Errno) -> ProcessError {
    ProcessError::SpawnFailed(error.to_string())
}

#[cfg(target_os = "macos")]
fn io_err(error: io::Errno) -> ProcessError {
    ProcessError::SpawnFailed(error.to_string())
}

#[cfg(all(test, target_os = "macos"))]
mod tests;
