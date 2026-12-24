//! Guest-independent probes the worker runs for destroyed-custody retirement.
//!
//! These run from the sealed, read-only supervisor artifact rather than an interpreter from the guest's
//! writable rootfs: a root guest can replace `/bin/sh`, so a shell script's output could not prove anything
//! about custody. Both modes make the reporting process non-dumpable first, so a same-uid guest process
//! cannot read or change its answer through ptrace, and both print bounded, exact evidence the worker
//! validates instead of trusting an exit code alone.

mod constants;

use std::collections::BTreeSet;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use constants::{
    RETIRE_ENVIRON_PAUSE, RETIRE_MAX_ENVIRON_READS, RETIRE_MAX_MARKER_BYTES, RETIRE_MAX_PASSES, RETIRE_MAX_ROUNDS,
    RETIRE_MAX_TOKENS, RETIRE_PASS_PAUSE,
};

/// One process pinned by its PID and `/proc` stat start time.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Token {
    pid: u32,
    start_time: u64,
}

impl Token {
    fn parse(text: &str) -> Option<Self> {
        let (pid, start) = text.split_once(':')?;
        let pid = pid.parse::<u32>().ok().filter(|pid| *pid > 1)?;
        let start = start.parse::<u64>().ok().filter(|start| *start > 0)?;
        Some(Self { pid, start_time: start })
    }
}

/// The kernel's flag for a kernel thread in the stat flags field.
const PF_KTHREAD: u64 = 0x0020_0000;

/// One live `/proc/<pid>/stat` snapshot.
#[derive(Clone, Copy)]
struct Stat {
    state: u8,
    parent: u32,
    kernel_thread: bool,
    threads: u64,
    start_time: u64,
    /// The length the kernel gives the process's environment, once its image is in place. An `execve`
    /// publishes the new address space first and the bounds of its environment later, so until then
    /// `/proc/<pid>/environ` reads as empty and proves nothing.
    environment_len: Option<usize>,
}

#[derive(Debug)]
enum StatError {
    Absent,
    Unproven,
}

fn read_stat(pid: u32) -> Result<Stat, StatError> {
    let bytes = match std::fs::read(format!("/proc/{pid}/stat")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(StatError::Absent),
        Err(error) if error.raw_os_error() == Some(libc::ESRCH) => return Err(StatError::Absent),
        Err(_) => return Err(StatError::Unproven),
    };
    parse_stat(&bytes)
}

fn parse_stat(bytes: &[u8]) -> Result<Stat, StatError> {
    let end = bytes
        .iter()
        .rposition(|byte| *byte == b')')
        .ok_or(StatError::Unproven)?;
    let fields: Vec<&[u8]> = bytes[end + 1..]
        .split(|byte| byte.is_ascii_whitespace())
        .filter(|field| !field.is_empty())
        .collect();
    let field = |index: usize| fields.get(index).ok_or(StatError::Unproven);
    let state = *field(0)?.first().ok_or(StatError::Unproven)?;
    let parent = std::str::from_utf8(field(1)?)
        .map_err(|_| StatError::Unproven)?
        .parse::<u32>()
        .map_err(|_| StatError::Unproven)?;
    let number = |index: usize| {
        std::str::from_utf8(field(index)?)
            .map_err(|_| StatError::Unproven)?
            .parse::<u64>()
            .map_err(|_| StatError::Unproven)
    };
    let kernel_thread = number(6)? & PF_KTHREAD != 0;
    let threads = number(17)?;
    let start_time = number(19)?;
    // The ELF loader sets the data segment's start only after the environment's bounds are final. Both
    // read as zero before that, and for a process this one may not inspect.
    let environment_len = match (number(42), number(47), number(48)) {
        (Ok(start_data), Ok(start), Ok(end)) if start_data != 0 => {
            end.checked_sub(start).and_then(|length| usize::try_from(length).ok())
        }
        _ => None,
    };
    // A zero start time is a valid kernel-thread stat (kthreadd and its early children), not an
    // unreadable one: the walks skip such processes by identity instead of failing the census.
    Ok(Stat {
        state,
        parent,
        kernel_thread,
        threads,
        start_time,
        environment_len,
    })
}

/// Whether the process still runs. A dead state describes only the thread group's leader: the other
/// threads outlive it, and one that calls `execve` takes over its PID. The process has ended only when
/// the dead leader is the one thread left. No threads at all means the leader was released during the
/// read, so the next read shows whether another thread took its place.
fn live(stat: &Stat) -> bool {
    !matches!(stat.state, b'Z' | b'X') || stat.threads != 1
}

fn hide_report() -> Result<(), ()> {
    crate::linux::hide_capability_report().map_err(|_| ())
}

fn print(word: &str) -> i32 {
    let _ = std::io::stdout().write_all(word.as_bytes());
    let _ = std::io::stdout().flush();
    0
}

fn refuse(reason: &str) -> i32 {
    let _ = std::io::stderr().write_all(reason.as_bytes());
    43
}

/// `--pinned-identity <pid> <start>`: reports `alive` when that exact process is still live, `gone` only
/// with affirmative evidence (no such PID, a different process at that PID, or a zombie), and any other
/// outcome as an abnormal exit with a reason on stderr.
pub(crate) fn pinned_identity(pid: u32, start_time: u64) -> i32 {
    if hide_report().is_err() {
        return refuse("untrusted");
    }
    // Without a readable /proc nothing is provable; the guest cannot be allowed to make absence look true.
    if read_stat(unsafe { libc::getpid() } as u32).is_err() {
        return refuse("untrusted");
    }
    if pid <= 1 || start_time == 0 {
        return refuse("malformed");
    }
    match read_stat(pid) {
        Err(StatError::Absent) => print("gone"),
        Err(StatError::Unproven) => refuse("unreadable"),
        Ok(stat) if stat.start_time != start_time => print("gone"),
        Ok(stat) if !live(&stat) => print("gone"),
        Ok(_) => print("alive"),
    }
}

/// `--retire-family <signal> <marker> <root-start> [pid:start ...]`: retires the exact family — the pinned
/// tokens, every process carrying the exact `<marker>` environment entry, and every descendant of those —
/// with SIGSTOP freeze rounds and SIGKILL passes until none remains. `root-start` is the root command's
/// start time: a process that predates it can never be a family member, so a hidden environment on such a
/// process is a pre-launch sidecar rather than a member the census must prove. Prints each survivor as
/// `PID START` on stdout, and exits 0 when the census converged over a pinned family or signaled at least
/// one process (so a family the guest already killed still proves absence), 1 only when nothing was pinned
/// and nothing matched, 5 when the visible family was retired but a process the launch could have created
/// hides its environment, or never finishes an `execve`, so absence cannot be proven, and 3 when a live
/// member could not be signaled or the census did not converge.
pub(crate) fn retire_family(signal: i32, marker: &str, root_start: u64, tokens: &[String]) -> i32 {
    if hide_report().is_err() || signal != libc::SIGKILL {
        return 64;
    }
    if marker.is_empty()
        || marker.len() > RETIRE_MAX_MARKER_BYTES
        || marker.contains('\0')
        || root_start == 0
        || tokens.len() > RETIRE_MAX_TOKENS
    {
        return 64;
    }
    let mut known: BTreeSet<Token> = BTreeSet::new();
    for token in tokens {
        let Some(parsed) = Token::parse(token) else {
            return 64;
        };
        known.insert(parsed);
    }
    let self_pid = unsafe { libc::getpid() } as u32;
    // The census certifies absence from /proc alone, so it proves /proc is readable at all by reading its
    // own stat first: an unreadable or missing procfs certifies nothing, and the census reports itself
    // unconfirmed instead of converging over an empty view.
    if read_stat(self_pid).is_err() {
        return finish(3, &[]);
    }
    let mut failed = false;
    let mut stopped: Vec<Token> = Vec::new();

    // SIGSTOP the family until the census stops growing, so no member can fork between the walk and the kill.
    let mut converged = false;
    let mut unprovable = false;
    for _ in 0..RETIRE_MAX_ROUNDS {
        let family = match find_family(&known, marker.as_bytes(), self_pid, root_start) {
            Ok((family, _hidden)) => family,
            Err(()) => {
                resume(&stopped);
                return finish(3, &[]);
            }
        };
        for token in &family {
            if stopped.contains(token) {
                continue;
            }
            match signal_pinned(token, libc::SIGSTOP) {
                Ok(true) => stopped.push(*token),
                Ok(false) => {}
                Err(()) => {
                    resume(&stopped);
                    return finish(3, &[]);
                }
            }
        }
        let next = match find_family(&known, marker.as_bytes(), self_pid, root_start) {
            Ok((family, _hidden)) => family,
            Err(()) => {
                resume(&stopped);
                return finish(3, &[]);
            }
        };
        let new_members = next.iter().any(|token| !known.contains(token));
        known.extend(next);
        if !new_members {
            converged = true;
            break;
        }
    }
    if !converged {
        resume(&stopped);
        return finish(3, &[]);
    }

    let mut signaled: Vec<Token> = Vec::new();
    let mut found = false;
    let mut alive: Vec<Token> = Vec::new();
    let mut converged = false;
    for _ in 0..RETIRE_MAX_PASSES {
        let family = match find_family(&known, marker.as_bytes(), self_pid, root_start) {
            Ok((family, hidden)) => {
                // The flag reflects the final walk: a hidden process that ended before the last
                // pass does not keep the census's answer unprovable, and one that appears in it
                // does. The freeze rounds' views are superseded by this pass.
                unprovable = hidden;
                family
            }
            Err(()) => {
                failed = true;
                break;
            }
        };
        let mut new_this_pass = false;
        for token in &family {
            if known.insert(*token) {
                new_this_pass = true;
            }
        }
        for token in &family {
            if signaled.contains(token) {
                continue;
            }
            match signal_pinned(token, libc::SIGKILL) {
                Ok(true) => {
                    found = true;
                    signaled.push(*token);
                    new_this_pass = true;
                }
                Ok(false) => {}
                Err(()) => {
                    failed = true;
                    break;
                }
            }
        }
        alive.clear();
        for token in &family {
            match read_stat(token.pid) {
                Ok(stat) if stat.start_time == token.start_time && live(&stat) => alive.push(*token),
                // An unreadable member could still be alive: the census cannot confirm anything.
                Err(StatError::Unproven) => {
                    failed = true;
                    break;
                }
                _ => {}
            }
        }
        if failed {
            break;
        }
        if alive.is_empty() && !new_this_pass {
            // A confirming pass found nothing alive and nothing new: the family is retired.
            converged = true;
            break;
        }
        std::thread::sleep(RETIRE_PASS_PAUSE);
    }
    // Loop exhaustion without a confirming pass certifies nothing, even when the last pass found
    // nothing alive: report it unconfirmed instead of claiming complete retirement.
    if failed || !converged {
        resume(&stopped);
        return finish(3, &alive);
    }
    // A converged census that covered a pinned family proves absence even when the guest, not this scan,
    // killed every member: only a census with nothing pinned and nothing matched reports `1` (nothing
    // matched). A hidden environment on a process the launch could have created leaves the family
    // unprovable: the visible family is retired, and `5` keeps the holder from settling on it.
    finish(
        if unprovable {
            5
        } else if found || !tokens.is_empty() {
            0
        } else {
            1
        },
        &[],
    )
}

fn resume(stopped: &[Token]) {
    for token in stopped {
        // Best effort: a member that ended on its own needs no continuation.
        let _ = signal_pinned(token, libc::SIGCONT);
    }
}

/// Opens a descriptor for the exact process the token pins. The descriptor is taken before the identity
/// check, so a PID reused between the census and the signal can never stand in for the pinned process:
/// the kernel's own stat, read afterwards, must still match the pin, and the signal then goes through
/// the descriptor that refers to that process alone.
fn pinned_process(token: &Token) -> Result<Option<OwnedFd>, ()> {
    let descriptor = unsafe { libc::syscall(libc::SYS_pidfd_open, token.pid as i32, 0) };
    if descriptor < 0 {
        return match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => Ok(None),
            _ => Err(()),
        };
    }
    let descriptor = unsafe { OwnedFd::from_raw_fd(descriptor as i32) };
    match read_stat(token.pid) {
        Err(StatError::Absent) => Ok(None),
        Err(StatError::Unproven) => Err(()),
        Ok(stat) if stat.start_time == token.start_time && live(&stat) => Ok(Some(descriptor)),
        Ok(_) => Ok(None),
    }
}

/// Signals the exact process the token pins through its descriptor. `Ok(false)` is a process that ended
/// before the signal could reach it; `Err(())` is an identity that could not be proven or a signal the
/// kernel refused — neither may certify absence.
fn signal_pinned(token: &Token, signal: i32) -> Result<bool, ()> {
    let Some(descriptor) = pinned_process(token)? else {
        return Ok(false);
    };
    let result = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            descriptor.as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    if result < 0 {
        return match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ESRCH) => Ok(false),
            _ => Err(()),
        };
    }
    Ok(true)
}

fn finish(code: i32, survivors: &[Token]) -> i32 {
    let mut out = Vec::new();
    for token in survivors {
        out.extend_from_slice(format!("{} {}\n", token.pid, token.start_time).as_bytes());
    }
    let _ = std::io::stdout().write_all(&out);
    let _ = std::io::stdout().flush();
    code
}

/// Reads one process's environment, absent when the process ended and unproven when it cannot be
/// read — a non-dumpable process hides its environment from a reader without the ptrace privilege.
fn read_environ(pid: u32) -> Result<Vec<u8>, StatError> {
    match std::fs::read(format!("/proc/{pid}/environ")) {
        Ok(bytes) => Ok(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(StatError::Absent),
        Err(error) if error.raw_os_error() == Some(libc::ESRCH) => Err(StatError::Absent),
        Err(_) => Err(StatError::Unproven),
    }
}

/// Reads one process's whole environment. During an `execve` the environment reads as empty, or as cut
/// short when the old image goes away in the middle of the read, so a read counts only when the stat
/// taken after it confirms its length. It is repeated until then, and a process that never settles is
/// unproven rather than unmarked.
fn settled_environ(
    read: impl Fn(u32) -> Result<Stat, StatError>,
    environ: impl Fn(u32) -> Result<Vec<u8>, StatError>,
    pid: u32,
) -> Result<Vec<u8>, StatError> {
    for _ in 0..RETIRE_MAX_ENVIRON_READS {
        let environment = match environ(pid) {
            Err(StatError::Unproven) => return Err(StatError::Unproven),
            environment => environment,
        };
        let stat = read(pid)?;
        if stat.kernel_thread || !live(&stat) {
            return Err(StatError::Absent);
        }
        if let Ok(environment) = environment
            && stat.environment_len == Some(environment.len())
        {
            return Ok(environment);
        }
        std::thread::sleep(RETIRE_ENVIRON_PAUSE);
    }
    Err(StatError::Unproven)
}

/// The family the marker and the pinned tokens name, including every descendant of those processes.
/// `root_start` is the root command's start time: a process that predates it can never be a family
/// member, so hidden environments on such processes are sidecars, not members.
fn find_family(
    known: &BTreeSet<Token>,
    marker: &[u8],
    self_pid: u32,
    root_start: u64,
) -> Result<(BTreeSet<Token>, bool), ()> {
    let environ = |pid| settled_environ(read_stat, read_environ, pid);
    find_family_with(read_stat, environ, known, marker, self_pid, root_start)
}

/// [`find_family`] with the stat and environment readers injectable, so the census's fail-closed
/// handling of an unreadable stat or environment, and its marker-to-identity binding, are provable
/// without arranging an unreadable `/proc` entry or a PID reuse.
fn find_family_with(
    read: impl Fn(u32) -> Result<Stat, StatError>,
    environ: impl Fn(u32) -> Result<Vec<u8>, StatError>,
    known: &BTreeSet<Token>,
    marker: &[u8],
    self_pid: u32,
    root_start: u64,
) -> Result<(BTreeSet<Token>, bool), ()> {
    let mut family: BTreeSet<Token> = BTreeSet::new();
    // Whether a process the launch could have created hid its environment: the family cannot be
    // proven absent over a view that hides it, though everything visible is still retired.
    let mut unprovable = false;
    for token in known {
        if token.pid == self_pid {
            continue;
        }
        match read(token.pid) {
            // A pinned member whose identity cannot be read is not absent: the census cannot prove
            // anything about it, so it fails closed instead of certifying the family gone.
            Err(StatError::Unproven) => return Err(()),
            Ok(stat) if stat.start_time == token.start_time && live(&stat) => {
                family.insert(*token);
            }
            _ => {}
        }
    }
    for entry in std::fs::read_dir("/proc").map_err(|_| ())? {
        let Ok(entry) = entry else { continue };
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        if pid <= 1 || pid == self_pid {
            continue;
        }
        let identity = match read(pid) {
            Ok(stat) => stat,
            // A process whose identity cannot be read inside the marker walk is not absent: the
            // census cannot prove anything about it, so it fails closed instead of omitting it.
            Err(StatError::Unproven) => return Err(()),
            // The process ended (or was replaced before the read): nothing to inspect here.
            _ => continue,
        };
        // A kernel thread or an ended process holds no marker environment.
        if identity.start_time == 0 || identity.kernel_thread || !live(&identity) {
            continue;
        }
        let environment = match environ(pid) {
            Ok(environment) => environment,
            Err(StatError::Absent) => continue,
            // A hidden environment on a process that predates the root command belongs to a sidecar
            // the launch cannot have created: it can never be a family member, so it is skipped.
            Err(StatError::Unproven) if identity.start_time < root_start => continue,
            // A hidden environment on a process the launch could have created could belong to a
            // marked family member: the family cannot be proven absent over a view that hides it.
            // Everything visible is still retired; the census reports the family unprovable.
            Err(StatError::Unproven) => {
                unprovable = true;
                continue;
            }
        };
        if !environment.split(|byte| *byte == 0).any(|entry| entry == marker) {
            continue;
        }
        match read(pid) {
            Ok(stat) if stat.start_time == identity.start_time && live(&stat) => {
                family.insert(Token {
                    pid,
                    start_time: stat.start_time,
                });
            }
            Ok(stat) if stat.start_time == identity.start_time => {}
            Err(StatError::Absent) => {}
            // The identity changed between the marker read and the pin — the PID was reused inside
            // the discovery window — or the stat cannot be read: the census cannot bind the marker
            // to a process and certifies nothing here.
            _ => return Err(()),
        }
    }
    for _ in 0..RETIRE_MAX_ROUNDS {
        let mut added = false;
        for entry in std::fs::read_dir("/proc").map_err(|_| ())? {
            let Ok(entry) = entry else { continue };
            let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else {
                continue;
            };
            if pid <= 1 || pid == self_pid {
                continue;
            }
            let stat = match read(pid) {
                Ok(stat) => stat,
                // A process whose stat cannot be read could be a live descendant of the family: the
                // census cannot prove anything about it, so it fails closed instead of skipping it.
                Err(StatError::Unproven) => return Err(()),
                // The process ended before this read.
                _ => continue,
            };
            // A kernel thread (its start time is zero in the initial pid namespace) is never a
            // descendant of the family: skip it by identity rather than failing the census on it.
            if !live(&stat) || stat.start_time == 0 {
                continue;
            }
            let token = Token {
                pid,
                start_time: stat.start_time,
            };
            if family.contains(&token) {
                continue;
            }
            let Some(member) = family.iter().find(|member| member.pid == stat.parent) else {
                continue;
            };
            match read(stat.parent) {
                Ok(parent) if parent.start_time == member.start_time => {}
                Err(StatError::Unproven) => return Err(()),
                _ => continue,
            }
            if family.insert(token) {
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    Ok((family, unprovable))
}

#[cfg(test)]
mod exec_tests;
#[cfg(any(test, feature = "test-support"))]
pub(crate) mod tests;
