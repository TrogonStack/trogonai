mod native_child;
mod signal_dispatch;
mod writer;
use native_child::{Prepared, Root, spawn};
use writer::Writer;

use std::collections::{BTreeMap, VecDeque};
use std::ffi::CString;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use trogon_std::env::{EnumerateEnv, SystemEnv};

use crate::protocol::{
    Command, DEFAULT_RELEASE_TIMEOUT_MS, ErrorCode, EventWire as Event, ExecutionId, Identity, MAX_CHILDREN,
    MAX_DATA_BYTES, MAX_FRAME_BYTES, Phase, Stream, VERSION, decode_command, encode_event,
};

mod constants;
use constants::{
    ACK_TIMEOUT, CLEANUP_NOTICE, FAMILY_REPORT_DELIVERY_ATTEMPTS, FAMILY_REPORT_DELIVERY_PAUSE, INIT_TIMEOUT,
    QUEUED_CONTROL_LIMIT, QUEUED_DATA_LIMIT,
};
static EXTERNAL_SIGNAL: AtomicI32 = AtomicI32::new(0);

extern "C" fn remember_signal(signal: i32) {
    EXTERNAL_SIGNAL.store(signal, Ordering::Relaxed);
}

#[derive(Clone, Copy)]
struct RootStatus {
    code: Option<i32>,
    signal: Option<i32>,
}

impl RootStatus {
    fn from_siginfo(info: &libc::siginfo_t) -> Result<Self, ErrorCode> {
        let value = unsafe { info.si_status() };
        match info.si_code {
            libc::CLD_EXITED => Ok(Self {
                code: Some(value),
                signal: None,
            }),
            libc::CLD_KILLED | libc::CLD_DUMPED => Ok(Self {
                code: None,
                signal: Some(value),
            }),
            _ => Err(ErrorCode::IdentityUnknown),
        }
    }

    fn from_raw(status: i32) -> Option<Self> {
        if libc::WIFEXITED(status) {
            Some(Self {
                code: Some(libc::WEXITSTATUS(status)),
                signal: None,
            })
        } else if libc::WIFSIGNALED(status) {
            Some(Self {
                code: None,
                signal: Some(libc::WTERMSIG(status)),
            })
        } else {
            None
        }
    }
}

fn errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)
}

fn nonblocking(fd: RawFd) -> Result<(), ErrorCode> {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(ErrorCode::IoFailure);
        }
    }
    Ok(())
}

fn pipe() -> Result<(OwnedFd, OwnedFd), ErrorCode> {
    let mut descriptors = [-1; 2];
    if unsafe { libc::pipe2(descriptors.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
        return Err(ErrorCode::IoFailure);
    }
    Ok(unsafe {
        (
            OwnedFd::from_raw_fd(descriptors[0]),
            OwnedFd::from_raw_fd(descriptors[1]),
        )
    })
}

fn pidfd(pid: i32) -> Result<OwnedFd, ErrorCode> {
    let descriptor = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if descriptor < 0 {
        return Err(ErrorCode::IdentityUnknown);
    }
    Ok(unsafe { OwnedFd::from_raw_fd(descriptor as RawFd) })
}

fn signal_pidfd(fd: &OwnedFd, signal: i32) -> Result<bool, ErrorCode> {
    let result = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    if result < 0 {
        return if errno() == libc::ESRCH {
            Ok(false)
        } else {
            Err(ErrorCode::IdentityUnknown)
        };
    }
    Ok(true)
}

fn readable(fd: &OwnedFd) -> Result<bool, ErrorCode> {
    let mut poll = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let result = unsafe { libc::poll(&mut poll, 1, 0) };
    if result < 0 {
        if errno() == libc::EINTR {
            return Ok(false);
        }
        return Err(ErrorCode::IoFailure);
    }
    Ok(poll.revents & libc::POLLIN != 0)
}

struct ChildSnapshot {
    children: Vec<i32>,
    has_more: bool,
}

fn parse_children(bytes: &[u8], truncated: bool, limit: usize) -> Result<ChildSnapshot, ErrorCode> {
    let complete_end = bytes
        .iter()
        .rposition(u8::is_ascii_whitespace)
        .map_or(0, |position| position + 1);
    let mut snapshot = ChildSnapshot {
        children: Vec::new(),
        has_more: truncated || complete_end != bytes.len(),
    };
    for text in bytes[..complete_end]
        .split(u8::is_ascii_whitespace)
        .filter(|text| !text.is_empty())
    {
        if snapshot.children.len() == limit {
            snapshot.has_more = true;
            break;
        }
        if !text.iter().all(u8::is_ascii_digit) {
            return Err(ErrorCode::IdentityUnknown);
        }
        let child = std::str::from_utf8(text)
            .map_err(|_| ErrorCode::IdentityUnknown)?
            .parse::<i32>()
            .map_err(|_| ErrorCode::IdentityUnknown)?;
        if child <= 0 {
            return Err(ErrorCode::IdentityUnknown);
        }
        snapshot.children.push(child);
    }
    Ok(snapshot)
}

fn direct_children(limit: usize) -> Result<ChildSnapshot, ErrorCode> {
    let id = unsafe { libc::getpid() };
    let mut value = Vec::new();
    let bound = limit * 16 + 1;
    std::fs::File::open(format!("/proc/self/task/{id}/children"))
        .map_err(|_| ErrorCode::IdentityUnknown)?
        .take(bound as u64)
        .read_to_end(&mut value)
        .map_err(|_| ErrorCode::IdentityUnknown)?;
    parse_children(&value, value.len() == bound, limit)
}

fn identity(pid: i32) -> Result<(Identity, i32, i32), ErrorCode> {
    let value = std::fs::read_to_string(format!("/proc/{pid}/stat")).map_err(|_| ErrorCode::IdentityUnknown)?;
    let end = value.rfind(')').ok_or(ErrorCode::IdentityUnknown)?;
    let fields: Vec<_> = value[end + 1..].split_whitespace().collect();
    let field = |index: usize| fields.get(index).ok_or(ErrorCode::IdentityUnknown);
    let group = field(2)?.parse::<i32>().map_err(|_| ErrorCode::IdentityUnknown)?;
    let session = field(3)?.parse::<i32>().map_err(|_| ErrorCode::IdentityUnknown)?;
    let start_time = field(19)?.parse::<u64>().map_err(|_| ErrorCode::IdentityUnknown)?;
    Ok((
        Identity {
            pid: pid as u32,
            start_time,
        },
        group,
        session,
    ))
}

unsafe fn disposition(signal: i32, handler: libc::sighandler_t) -> Result<(), ErrorCode> {
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = handler;
    unsafe {
        libc::sigemptyset(&mut action.sa_mask);
    }
    action.sa_flags = 0;
    if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } < 0 {
        return Err(ErrorCode::KernelPrerequisite);
    }
    Ok(())
}

/// Held children inherit `PR_SET_DUMPABLE=0` until exec, and their identity is read from
/// `/proc/{pid}/stat`. When `/proc` is mounted with `hidepid` and this process is neither
/// in the mount's `gid=` group nor holds `CAP_SYS_PTRACE`, that read fails, so every init
/// would fail with `IdentityUnknown`. Check it with a live non-dumpable child instead of
/// parsing mount options, so exemptions the kernel honours are honoured here too.
fn nondumpable_child_visible(read: impl FnOnce(i32) -> Result<(), ErrorCode>) -> Result<(), ErrorCode> {
    let parent = unsafe { libc::getpid() };
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Err(ErrorCode::KernelPrerequisite);
    }
    if pid == 0 {
        // Only async-signal-safe calls: stay alive, non-dumpable and unexeced until killed.
        unsafe {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) < 0 || libc::getppid() != parent {
                libc::_exit(0);
            }
            loop {
                libc::pause();
            }
        }
    }
    let visible = read(pid);
    let killed = unsafe { libc::kill(pid, libc::SIGKILL) } == 0;
    let mut status = 0;
    let reaped = loop {
        let result = unsafe { libc::waitpid(pid, &mut status, 0) };
        if result >= 0 || errno() != libc::EINTR {
            break result == pid;
        }
    };
    match (visible, killed, reaped) {
        (Ok(()), true, true) => Ok(()),
        _ => Err(ErrorCode::KernelPrerequisite),
    }
}

/// Makes the capability-reporting process non-dumpable, the same protection `probe` gives itself,
/// so a same-uid process in the container cannot read or change its report through ptrace while
/// it runs. The window between exec and this call cannot be closed by the report itself; the
/// worker treats every other inconsistency as a failure to prove the container safe.
pub fn hide_capability_report() -> Result<(), ErrorCode> {
    unsafe {
        if libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) < 0 {
            return Err(ErrorCode::KernelPrerequisite);
        }
    }
    Ok(())
}

pub fn probe() -> Result<(), ErrorCode> {
    unsafe {
        if libc::getpid() <= 1
            || libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) < 0
            || libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) < 0
            || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) < 0
        {
            return Err(ErrorCode::KernelPrerequisite);
        }
        disposition(libc::SIGCHLD, libc::SIG_DFL)?;
        disposition(libc::SIGPIPE, libc::SIG_IGN)?;
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGQUIT] {
            disposition(signal, remember_signal as *const () as libc::sighandler_t)?;
        }
        let mut mask: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut mask);
        if libc::sigprocmask(libc::SIG_SETMASK, &mask, std::ptr::null_mut()) < 0 {
            return Err(ErrorCode::KernelPrerequisite);
        }
        let mut stat: libc::statfs = std::mem::zeroed();
        if libc::statfs(c"/proc".as_ptr(), &mut stat) < 0 || stat.f_type as u64 != 0x9fa0 {
            return Err(ErrorCode::KernelPrerequisite);
        }
        let children = direct_children(MAX_CHILDREN)?;
        if !children.children.is_empty() || children.has_more {
            return Err(ErrorCode::KernelPrerequisite);
        }
        nondumpable_child_visible(|pid| identity(pid).map(drop))?;
        let own = pidfd(libc::getpid())?;
        signal_pidfd(&own, 0)?;
        // Child descriptor isolation uses the same syscall before any user exec.
        if libc::syscall(libc::SYS_close_range, u32::MAX, u32::MAX, 0) < 0 {
            return Err(ErrorCode::KernelPrerequisite);
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExecObservation {
    Pending,
    Complete,
}

#[derive(Clone, Copy)]
struct SignalRequest {
    request_id: u64,
    signal: i32,
    outcome: Option<Result<bool, ErrorCode>>,
}

struct Supervisor {
    family_limit: usize,
    execution: ExecutionId,
    phase: Phase,
    root: Option<Root>,
    writer: Writer,
    input: Vec<u8>,
    discard_input: bool,
    deferred_input: Vec<u8>,
    input_closed: bool,
    released: bool,
    canceled: bool,
    timed_out: bool,
    reaped: u64,
    entered: Instant,
    release_deadline: Option<Instant>,
    command_timeout: Option<Duration>,
    command_deadline: Option<Instant>,
    cleanup_started: Option<Instant>,
    cleanup_notice: bool,
    process_limit_notice: bool,
    terminal_at: Option<Instant>,
    acknowledged: bool,
    signal_request: Option<SignalRequest>,
    exec_observation: ExecObservation,
    pending_terminal: Option<Event>,
    pending_errors: VecDeque<(ErrorCode, bool)>,
    pending_root_exit: Option<RootStatus>,
    release_requested: bool,
    /// The identities of family members already reported to the holder: the root at its spawn plus every
    /// member since adopted as the family's subreaper. Only members missing from it trigger a `family` report.
    reported: BTreeMap<u32, u64>,
}

impl Supervisor {
    fn new(execution: ExecutionId, family_limit: usize) -> Self {
        Self {
            execution,
            family_limit,
            phase: Phase::AwaitingInit,
            root: None,
            writer: Writer::new(),
            input: Vec::new(),
            discard_input: false,
            deferred_input: Vec::new(),
            input_closed: false,
            released: false,
            canceled: false,
            timed_out: false,
            reaped: 0,
            entered: Instant::now(),
            release_deadline: None,
            command_timeout: None,
            command_deadline: None,
            cleanup_started: None,
            cleanup_notice: false,
            process_limit_notice: false,
            terminal_at: None,
            acknowledged: false,
            signal_request: None,
            exec_observation: ExecObservation::Pending,
            pending_terminal: None,
            pending_errors: VecDeque::new(),
            pending_root_exit: None,
            release_requested: false,
            reported: BTreeMap::new(),
        }
    }

    fn control_pending(&self) -> bool {
        !self.pending_errors.is_empty()
            || self.pending_root_exit.is_some()
            || self.release_requested
            || self.pending_terminal.is_some()
    }

    fn admit_control(&mut self) {
        while let Some(&(code, uncertain)) = self.pending_errors.front() {
            if self
                .writer
                .queue(Event::Error {
                    execution_id: self.execution.clone(),
                    code,
                    uncertain: uncertain.into(),
                })
                .is_err()
            {
                return;
            }
            self.pending_errors.pop_front();
        }
        if let Some(status) = self.pending_root_exit {
            if self
                .writer
                .queue(Event::RootExited {
                    execution_id: self.execution.clone(),
                    exit_code: status.code,
                    signal: status.signal,
                })
                .is_err()
            {
                return;
            }
            self.pending_root_exit = None;
        }
    }

    fn error(&mut self, code: ErrorCode, uncertain: bool) {
        // Repeated observations share a receipt while the finite error domain is backpressured.
        if !self.pending_errors.contains(&(code, uncertain)) {
            self.pending_errors.push_back((code, uncertain));
        }
        self.admit_control();
        if !self.pending_errors.is_empty() {
            self.begin_drain();
        }
    }

    fn try_release(&mut self) {
        if !self.release_requested || self.phase != Phase::Held {
            return;
        }
        let reservation = self.writer.reserve_control(&Event::Released {
            execution_id: self.execution.clone(),
        });
        if self.release_deadline.is_some_and(|time| Instant::now() >= time) {
            self.timed_out = true;
            self.begin_drain();
            return;
        }
        let reservation = match reservation {
            Ok(reservation) => reservation,
            Err(_) if !self.writer.closed => return,
            Err(code) => {
                self.error(code, true);
                self.begin_drain();
                return;
            }
        };
        let result = self
            .root
            .as_mut()
            .and_then(|root| root.gate.take())
            .map(|gate| unsafe { libc::write(gate.as_raw_fd(), b"R".as_ptr().cast(), 1) == 1 })
            .unwrap_or(false);
        if !result {
            self.error(ErrorCode::IoFailure, true);
            self.begin_drain();
            return;
        }
        self.writer.commit_control(reservation);
        self.release_requested = false;
        self.released = true;
        self.phase = Phase::Running;
        self.command_deadline = self.command_timeout.map(|timeout| Instant::now() + timeout);
    }

    fn begin_drain(&mut self) {
        if matches!(self.phase, Phase::Absent) || self.pending_terminal.is_some() {
            return;
        }
        self.canceled = true;
        self.release_requested = false;
        self.phase = Phase::Draining;
        self.cleanup_started.get_or_insert_with(Instant::now);
        if let Some(root) = &mut self.root {
            root.gate.take();
        }
    }

    fn process_limit(&mut self) {
        if !self.process_limit_notice {
            self.process_limit_notice = true;
            self.error(ErrorCode::ProcessLimit, true);
        }
        self.begin_drain();
    }

    fn command(&mut self, command: Command) {
        if command.execution_id() != &self.execution {
            self.error(ErrorCode::WrongExecution, false);
            return;
        }
        match command {
            Command::Init { .. } if self.phase == Phase::AwaitingInit => {
                let prepared = match Prepared::from_command(command) {
                    Ok(prepared) => prepared,
                    Err(code) => {
                        self.error(code, false);
                        return;
                    }
                };
                match spawn(&prepared) {
                    Ok(root) => {
                        let helper = match identity(unsafe { libc::getpid() }) {
                            Ok((identity, _, _)) => identity,
                            Err(code) => {
                                self.root = Some(root);
                                self.error(code, true);
                                self.begin_drain();
                                return;
                            }
                        };
                        let event = Event::Ready {
                            version: VERSION,
                            execution_id: self.execution.clone(),
                            helper,
                            root: root.identity,
                            process_group: root.pid,
                            session: root.pid,
                        };
                        // The root is the family's first member; reporting starts from it, so the first census
                        // after release reports nothing until the kernel reparents a descendant to the helper.
                        self.reported.insert(root.identity.pid, root.identity.start_time);
                        self.root = Some(root);
                        self.phase = Phase::Held;
                        self.command_timeout = prepared.timeout;
                        self.release_deadline = Some(Instant::now() + prepared.release_timeout);
                        if self.writer.queue(event).is_err() {
                            self.begin_drain();
                        }
                    }
                    Err(error) => {
                        self.error(error.code(), true);
                        self.begin_drain();
                    }
                }
            }
            Command::Release { .. } if self.phase == Phase::Held => {
                self.release_requested = true;
                self.try_release();
            }
            Command::Signal { request_id, signal, .. } if self.phase != Phase::AwaitingInit => {
                let request_id = request_id.get();
                let signal = signal.get();
                if let Some(previous) = self.signal_request
                    && request_id <= previous.request_id
                {
                    if request_id != previous.request_id || signal != previous.signal {
                        self.error(ErrorCode::InvalidCommand, false);
                    } else {
                        self.signal_result(
                            request_id,
                            signal,
                            previous.outcome.unwrap_or(Err(ErrorCode::CleanupPending)),
                        );
                    }
                    return;
                }
                self.signal_request = Some(SignalRequest {
                    request_id,
                    signal,
                    outcome: None,
                });
                let result = if self.phase == Phase::Absent {
                    Ok(false)
                } else if signal == libc::SIGKILL {
                    self.begin_drain();
                    self.hard_signal()
                } else {
                    self.soft_signal(signal)
                };
                self.signal_request = Some(SignalRequest {
                    request_id,
                    signal,
                    outcome: Some(result),
                });
                self.signal_result(request_id, signal, result);
            }
            Command::Status { .. } => self.status(),
            Command::Acknowledge { .. } if self.phase == Phase::Absent => {
                self.acknowledged = true;
            }
            _ => self.error(ErrorCode::WrongPhase, false),
        }
    }

    fn signal_result(&mut self, request_id: u64, signal: i32, result: Result<bool, ErrorCode>) {
        match result {
            Ok(delivered) => {
                if self
                    .writer
                    .queue(Event::SignalResult {
                        execution_id: self.execution.clone(),
                        request_id,
                        signal,
                        delivered: delivered.into(),
                    })
                    .is_err()
                {
                    self.begin_drain();
                }
                if self.phase == Phase::Absent {
                    self.status();
                }
            }
            Err(code) => {
                self.error(code, true);
                self.begin_drain();
            }
        }
    }

    fn status(&mut self) {
        let _ = self.writer.queue(Event::Status {
            execution_id: self.execution.clone(),
            phase: self.phase,
        });
    }

    fn soft_signal(&mut self, signal: i32) -> Result<bool, ErrorCode> {
        if self.root.is_none() {
            return Ok(false);
        }
        signal_dispatch::send(self.family_limit, signal)
    }

    fn hard_signal(&mut self) -> Result<bool, ErrorCode> {
        let mut delivered = false;
        let mut failure = None;
        let root_pid = self.root.as_ref().map(|root| root.pid);
        if let Some(root) = &self.root
            && !root.reaped
        {
            match signal_pidfd(&root.pidfd, libc::SIGKILL) {
                Ok(sent) => delivered |= sent,
                Err(code) => {
                    failure.get_or_insert(code);
                }
            }
        }
        let children = direct_children(self.family_limit)?;
        if children.has_more {
            self.process_limit();
        }
        for child in children.children {
            if Some(child) != root_pid {
                match pidfd(child).and_then(|descriptor| signal_pidfd(&descriptor, libc::SIGKILL)) {
                    Ok(sent) => delivered |= sent,
                    Err(code) => {
                        failure.get_or_insert(code);
                    }
                }
            }
        }
        failure.map_or(Ok(delivered), Err)
    }

    fn read_input(&mut self) {
        let mut bytes = [0_u8; 8192];
        for _ in 0..8 {
            let count = if self.deferred_input.is_empty() {
                unsafe { libc::read(0, bytes.as_mut_ptr().cast(), bytes.len()) }
            } else {
                let count = self.deferred_input.len();
                bytes[..count].copy_from_slice(&self.deferred_input);
                self.deferred_input.clear();
                count as isize
            };
            if count == 0 {
                self.input_closed = true;
                self.begin_drain();
                return;
            }
            if count < 0 {
                match errno() {
                    libc::EAGAIN | libc::EINTR => return,
                    _ => {
                        self.input_closed = true;
                        self.begin_drain();
                        return;
                    }
                }
            }
            for (index, byte) in bytes[..count as usize].iter().enumerate() {
                if self.discard_input {
                    if *byte == b'\n' {
                        self.discard_input = false;
                    }
                    continue;
                }
                if *byte == b'\n' {
                    let input = std::mem::take(&mut self.input);
                    match decode_command(&input) {
                        Ok(command) => self.command(command),
                        Err(_) => self.error(ErrorCode::InvalidFrame, false),
                    }
                } else if self.input.len() < MAX_FRAME_BYTES {
                    self.input.push(*byte);
                } else {
                    self.input.clear();
                    self.discard_input = true;
                    self.error(ErrorCode::InvalidFrame, false);
                }
                if self.control_pending() {
                    self.deferred_input.extend_from_slice(&bytes[index + 1..count as usize]);
                    return;
                }
            }
        }
    }

    fn read_output(&mut self, stream: Stream) {
        for _ in 0..8 {
            let Some(root) = &mut self.root else {
                return;
            };
            let descriptor = match stream {
                Stream::Stdout => root.stdout.as_ref(),
                Stream::Stderr => root.stderr.as_ref(),
            };
            let Some(descriptor) = descriptor else {
                return;
            };
            let mut bytes = [0_u8; MAX_DATA_BYTES];
            let count = unsafe { libc::read(descriptor.as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len()) };
            if count == 0 {
                match stream {
                    Stream::Stdout => {
                        root.stdout.take();
                    }
                    Stream::Stderr => {
                        root.stderr.take();
                    }
                }
                return;
            }
            if count < 0 {
                match errno() {
                    libc::EAGAIN | libc::EINTR => return,
                    _ => {
                        self.writer.truncate(stream);
                        return;
                    }
                }
            }
            let _ = self.writer.queue(Event::Output {
                execution_id: self.execution.clone(),
                stream,
                data: bytes[..count as usize].to_vec(),
            });
        }
    }

    fn observe_exec(&mut self) {
        if self.phase == Phase::Absent || self.exec_observation == ExecObservation::Complete {
            return;
        }
        let Some(root) = &self.root else {
            return;
        };
        let descriptor = root.setup.as_raw_fd();
        let mut data = [0_u8; 5];
        for _ in 0..8 {
            let count = unsafe { libc::read(descriptor, data.as_mut_ptr().cast(), data.len()) };
            if count < 0 {
                match errno() {
                    libc::EINTR => continue,
                    libc::EAGAIN => return,
                    _ => {
                        self.exec_observation = ExecObservation::Complete;
                        self.error(ErrorCode::IoFailure, true);
                        return;
                    }
                }
            }
            self.exec_observation = ExecObservation::Complete;
            if count > 0 {
                self.error(ErrorCode::ExecFailed, false);
            }
            return;
        }
    }

    fn admit_terminal(&mut self) {
        self.admit_control();
        if !self.pending_errors.is_empty() || self.pending_root_exit.is_some() {
            return;
        }
        if let Some(event) = &self.pending_terminal
            && self.writer.queue(event.clone()).is_ok()
        {
            self.pending_terminal = None;
            self.phase = Phase::Absent;
        }
    }

    /// Reports the family to the holder when the kernel has reparented a new member to this supervisor since
    /// the last report. A descendant whose own parent died is adopted here — this process is the family's
    /// subreaper — and the holder must know that member's exact identity to retire the family if this
    /// supervisor is destroyed. Members that leave are never reported: the holder pins what it was told and
    /// checks each pin's liveness at retirement. An unreadable member is left for the census below, which
    /// turns it into a failure instead of reporting a partial family.
    fn report_family(&mut self, children: &[i32]) {
        // Reporting follows an initialized launch that is actually running: the root was recorded at Init, and
        // nothing can be adopted below a command still held before exec. A supervisor driven without an
        // initialized launch (state contracts) reports nothing.
        if self.root.is_none() || self.reported.is_empty() || !matches!(self.phase, Phase::Running | Phase::Draining) {
            return;
        }
        let mut members = Vec::with_capacity(children.len());
        let mut grown = false;
        for child in children {
            let Ok((member, _, _)) = identity(*child) else {
                return;
            };
            // Growth is a member whose pinned identity differs from the one last reported for that PID, so a
            // PID the kernel reused for a newly adopted descendant is reported again.
            grown |= self.reported.get(&member.pid) != Some(&member.start_time);
            members.push(member);
        }
        if !grown {
            return;
        }
        let event = Event::Family {
            execution_id: self.execution.clone(),
            members: members.clone(),
        };
        // The report must reach the holder before this supervisor can die: queue it and write it out now,
        // retrying briefly while output frames ahead of it drain, so transient backpressure never drains a
        // healthy command. A closed output pipe, or a report that still cannot be written after the bounded
        // wait, leaves the holder unable to retire this member after the supervisor is destroyed, so the
        // supervisor fails closed by draining the family itself while its subreaper authority still holds
        // every member.
        let mut queued = false;
        let mut delivered = false;
        for _ in 0..FAMILY_REPORT_DELIVERY_ATTEMPTS {
            if !queued {
                if self.writer.closed {
                    break;
                }
                if self.writer.queue(event.clone()).is_ok() {
                    queued = true;
                } else {
                    self.writer.flush();
                    if self.writer.closed {
                        break;
                    }
                    std::thread::sleep(FAMILY_REPORT_DELIVERY_PAUSE);
                    continue;
                }
            }
            self.writer.flush();
            if self.writer.closed {
                break;
            }
            if self.writer.pending.is_empty() {
                delivered = true;
                break;
            }
            std::thread::sleep(FAMILY_REPORT_DELIVERY_PAUSE);
        }
        if delivered {
            self.reported = members.iter().map(|member| (member.pid, member.start_time)).collect();
        } else {
            // Fail closed now, not on the next census: the drain's first sweep kills the root and every
            // direct child — the unreported member among them — while this supervisor still holds them.
            self.begin_drain();
            let _ = self.hard_signal();
        }
    }

    fn tick_family(&mut self) -> Result<(), ErrorCode> {
        self.admit_control();
        if self.pending_terminal.is_some() {
            self.admit_terminal();
            return Ok(());
        }
        let mut failure = None;
        if self.phase == Phase::Draining {
            failure = self.hard_signal().err();
        }
        let children = direct_children(self.family_limit)?;
        if children.has_more {
            self.process_limit();
            if let Err(code) = self.hard_signal() {
                failure.get_or_insert(code);
            }
        } else {
            self.report_family(&children.children);
        }
        for child in &children.children {
            let observed = (|| {
                let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
                let result = unsafe {
                    libc::waitid(
                        libc::P_PID,
                        *child as libc::id_t,
                        &mut info,
                        libc::WEXITED | libc::WNOHANG | libc::WNOWAIT | libc::__WALL,
                    )
                };
                if result < 0 {
                    return Err(ErrorCode::IdentityUnknown);
                }
                if unsafe { info.si_pid() } == 0 {
                    return Ok(());
                }
                if let Some(root) = self.root.as_mut().filter(|root| root.pid == *child) {
                    if root.status.is_none() && readable(&root.pidfd)? {
                        let status = RootStatus::from_siginfo(&info)?;
                        root.status = Some(status);
                        if self.released {
                            self.pending_root_exit = Some(status);
                        }
                    }
                } else {
                    let descriptor = pidfd(*child)?;
                    if !readable(&descriptor)? {
                        return Ok(());
                    }
                    let mut status = 0;
                    let result = unsafe { libc::waitpid(*child, &mut status, libc::__WALL | libc::WNOHANG) };
                    if result == *child {
                        self.reaped = self.reaped.saturating_add(1);
                    } else if result < 0 {
                        return Err(ErrorCode::IdentityUnknown);
                    }
                }
                Ok(())
            })();
            if let Err(code) = observed {
                failure.get_or_insert(code);
            }
        }
        self.admit_control();
        let children = direct_children(self.family_limit)?;
        if let Some(root) = &mut self.root
            && !root.reaped
            && root.status.is_some()
            && !children.has_more
            && children.children.iter().all(|child| *child == root.pid)
        {
            let mut status = 0;
            let result = unsafe { libc::waitpid(root.pid, &mut status, libc::__WALL | libc::WNOHANG) };
            if result != root.pid || RootStatus::from_raw(status).is_none() {
                failure.get_or_insert(ErrorCode::IdentityUnknown);
            } else {
                root.reaped = true;
                self.reaped = self.reaped.saturating_add(1);
            }
        }
        // Never reap an identity appearing after the snapshot without first pinning it.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let result = unsafe {
            libc::waitid(
                libc::P_ALL,
                0,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT | libc::__WALL,
            )
        };
        if let Some(code) = failure {
            return Err(code);
        }
        if result == 0 {
            return Ok(());
        }
        if errno() != libc::ECHILD {
            return Err(ErrorCode::IdentityUnknown);
        }
        if let Some(root) = &self.root
            && (!root.reaped || !readable(&root.pidfd)?)
        {
            return Err(ErrorCode::IdentityUnknown);
        }
        if self.phase == Phase::AwaitingInit {
            return Ok(());
        }
        self.observe_exec();
        if self.root.is_some() && self.exec_observation == ExecObservation::Pending {
            self.exec_observation = ExecObservation::Complete;
            self.error(ErrorCode::IoFailure, true);
        }
        self.read_output(Stream::Stdout);
        self.read_output(Stream::Stderr);
        if let Some(root) = &mut self.root {
            if root.stdout.take().is_some() {
                self.writer.truncate(Stream::Stdout);
            }
            if root.stderr.take().is_some() {
                self.writer.truncate(Stream::Stderr);
            }
        }
        let status = self.root.as_ref().and_then(|root| root.status);
        self.terminal_at = Some(Instant::now());
        self.pending_terminal = Some(Event::FamilyAbsent {
            execution_id: self.execution.clone(),
            released: self.released.into(),
            root_exit_code: self.released.then_some(status).flatten().and_then(|status| status.code),
            root_signal: self
                .released
                .then_some(status)
                .flatten()
                .and_then(|status| status.signal),
            timed_out: self.timed_out.into(),
            canceled: self.canceled.into(),
            reaped_count: self.reaped,
            stdout_truncated: self.writer.stdout_truncated.into(),
            stderr_truncated: self.writer.stderr_truncated.into(),
        });
        self.admit_terminal();
        Ok(())
    }

    fn start(&mut self, environment: BTreeMap<String, String>) -> i32 {
        if self
            .writer
            .queue(Event::Hello {
                version: VERSION,
                execution_id: self.execution.clone(),
                environment,
            })
            .is_err()
        {
            return 74;
        }
        self.run_loop()
    }

    fn run_loop(&mut self) -> i32 {
        loop {
            self.writer.flush();
            if self.writer.closed && !self.input_closed {
                self.input_closed = true;
                self.begin_drain();
            }
            self.admit_control();
            self.try_release();
            if !self.input_closed && !self.control_pending() {
                self.read_input();
            }
            let signal = EXTERNAL_SIGNAL.swap(0, Ordering::Relaxed);
            if signal != 0
                && self.pending_terminal.is_none()
                && let Err(code) = self.soft_signal(signal)
            {
                self.error(code, true);
            }
            if self.phase == Phase::AwaitingInit && (self.input_closed || self.entered.elapsed() >= INIT_TIMEOUT) {
                self.writer.flush();
                return if self.input_closed { 0 } else { 64 };
            }
            if self.pending_terminal.is_none()
                && self.phase == Phase::Held
                && self.release_deadline.is_some_and(|time| Instant::now() >= time)
            {
                self.timed_out = true;
                self.begin_drain();
            }
            if self.pending_terminal.is_none()
                && self.phase == Phase::Running
                && self.command_deadline.is_some_and(|time| Instant::now() >= time)
            {
                self.timed_out = true;
                self.begin_drain();
            }
            self.read_output(Stream::Stdout);
            self.read_output(Stream::Stderr);
            self.observe_exec();
            if !matches!(self.phase, Phase::AwaitingInit | Phase::Absent)
                && let Err(code) = self.tick_family()
            {
                self.error(code, true);
                self.begin_drain();
            }
            if self.pending_terminal.is_none()
                && self.phase == Phase::Draining
                && !self.cleanup_notice
                && self
                    .cleanup_started
                    .is_some_and(|time| time.elapsed() >= CLEANUP_NOTICE)
            {
                self.cleanup_notice = true;
                self.error(ErrorCode::CleanupPending, true);
            }
            self.writer.flush();
            if self.pending_terminal.is_some()
                && (self.writer.closed || self.terminal_at.is_some_and(|time| time.elapsed() >= ACK_TIMEOUT))
            {
                return 74;
            }
            if self.phase == Phase::Absent
                && (self.acknowledged
                    || self.input_closed
                    || self.terminal_at.is_some_and(|time| time.elapsed() >= ACK_TIMEOUT))
            {
                if self.writer.closed {
                    return 74;
                }
                if self.writer.pending.is_empty() && !self.control_pending() {
                    return 0;
                }
                if self.terminal_at.is_some_and(|time| time.elapsed() >= ACK_TIMEOUT) {
                    return 74;
                }
            }
            let mut polls = [
                libc::pollfd {
                    fd: if self.input_closed || self.control_pending() {
                        -1
                    } else {
                        0
                    },
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: if self.writer.pending.is_empty() || self.writer.closed {
                        -1
                    } else {
                        1
                    },
                    events: libc::POLLOUT,
                    revents: 0,
                },
                libc::pollfd {
                    fd: self
                        .root
                        .as_ref()
                        .and_then(|root| root.stdout.as_ref())
                        .map_or(-1, AsRawFd::as_raw_fd),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: self
                        .root
                        .as_ref()
                        .and_then(|root| root.stderr.as_ref())
                        .map_or(-1, AsRawFd::as_raw_fd),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            unsafe {
                libc::poll(polls.as_mut_ptr(), polls.len() as libc::nfds_t, 20);
            }
        }
    }
}

pub fn run(execution: ExecutionId, family_limit: usize) -> i32 {
    let mut supervisor = Supervisor::new(execution, family_limit);
    if let Err(code) = probe().and_then(|_| nonblocking(0)).and_then(|_| nonblocking(1)) {
        supervisor.error(code, false);
        supervisor.writer.flush();
        return 78;
    }
    let environment: Result<BTreeMap<_, _>, ErrorCode> = SystemEnv
        .vars_os()
        .into_iter()
        .map(|(key, value)| {
            Ok((
                key.into_string().map_err(|_| ErrorCode::InvalidCommand)?,
                value.into_string().map_err(|_| ErrorCode::InvalidCommand)?,
            ))
        })
        .collect();
    let environment = match environment {
        Ok(environment) if crate::Environment::new(environment.clone()).is_ok() => environment,
        _ => {
            supervisor.error(ErrorCode::InvalidCommand, false);
            supervisor.writer.flush();
            return 64;
        }
    };
    supervisor.start(environment)
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) mod tests;

#[cfg(any(test, feature = "test-support"))]
mod state_tests;

#[cfg(feature = "test-support")]
pub(crate) fn run_kernel_worker() -> i32 {
    tests::worker_main()
}
