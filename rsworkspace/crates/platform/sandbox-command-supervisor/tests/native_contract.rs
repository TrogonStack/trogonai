#![cfg(target_os = "linux")]

#[cfg(coverage)]
use trogon_std::env::ReadEnv;

use sandbox_command_supervisor::protocol::{
    Cancellation, Certainty, Delivery, PlatformSupport, ReleaseState, TimeoutState, Truncation,
};

use std::collections::BTreeMap;
use std::io::{BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command as Process, Stdio};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use sandbox_command_supervisor::protocol::{
    CommandWire as Command, ErrorCode, EventWire as Event, ExecutionId, Identity, Phase, Stream, VERSION, write_command,
};

fn read_event(reader: &mut impl std::io::BufRead) -> Result<Option<Event>, sandbox_command_supervisor::ProtocolError> {
    sandbox_command_supervisor::protocol::read_event(reader)
        .map(|event| event.map(sandbox_command_supervisor::Event::into_wire))
}

const WAIT: Duration = Duration::from_secs(8);
const MAX_CAPTURE_BYTES: usize = 2 * sandbox_command_supervisor::protocol::MAX_FRAME_BYTES;

struct Harness {
    process: Child,
    input: Option<ChildStdin>,
    events: Receiver<Event>,
    execution: ExecutionId,
    output: Vec<u8>,
    errors: Vec<u8>,
    next_signal: u64,
    custody: FamilyCustody,
}

impl Harness {
    fn start() -> Self {
        Self::start_binary(env!("CARGO_BIN_EXE_sandbox-command-supervisor"))
    }

    fn start_binary(binary: &str) -> Self {
        Self::start_command(Process::new(binary))
    }

    fn start_command(command: Process) -> Self {
        let mut harness = Self::spawn_command(command);
        assert!(matches!(harness.next(), Event::Hello { version: VERSION, .. }));
        harness
    }

    /// Starts the helper without waiting for hello, for callers that must serve seccomp
    /// notifications raised before hello, such as the probe's visibility fork.
    #[expect(
        clippy::unwrap_used,
        clippy::expect_used,
        reason = "A failed native fixture or contract assertion must terminate the test immediately"
    )]
    fn spawn_command(mut command: Process) -> Self {
        let custody = FamilyCustody::enter();
        let execution = ExecutionId::new("contract").unwrap();
        let mut process = command
            .args(["--execution-id", execution.as_str()])
            .env_clear()
            .envs(coverage_environment())
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start native helper");
        let output = process.stdout.take().unwrap();
        let (send, events) = std::sync::mpsc::sync_channel(64);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(output);
            while let Ok(Some(event)) = read_event(&mut reader) {
                if send.send(event).is_err() {
                    break;
                }
            }
        });
        let input = process.stdin.take();
        Self {
            process,
            input,
            events,
            execution,
            output: Vec::new(),
            errors: Vec::new(),
            next_signal: 1,
            custody,
        }
    }

    #[expect(
        clippy::expect_used,
        reason = "A failed native fixture or contract assertion must terminate the test immediately"
    )]
    fn send(&mut self, command: Command) {
        let mut bytes = Vec::new();
        write_command(&mut bytes, &command).expect("encode private command");
        write_control_until(
            self.input.as_mut().expect("open host control"),
            &bytes,
            Instant::now() + WAIT,
        )
        .expect("write private command before deadline");
    }

    #[expect(
        clippy::expect_used,
        reason = "A failed native fixture or contract assertion must terminate the test immediately"
    )]
    fn next(&mut self) -> Event {
        self.receive_control(WAIT).expect("bounded helper event")
    }

    fn receive_control(&mut self, timeout: Duration) -> Result<Event, std::sync::mpsc::RecvTimeoutError> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or(std::sync::mpsc::RecvTimeoutError::Timeout)?;
            let event = self.events.recv_timeout(remaining)?;
            match event {
                // Family reports are for the holder's tracking, not the control sequences these
                // harnesses drive; the adoption test below reads them from the raw channel.
                Event::Family { .. } => {}
                Event::Output {
                    stream: Stream::Stdout,
                    data,
                    ..
                } => {
                    assert!(self.output.len().saturating_add(data.len()) <= MAX_CAPTURE_BYTES);
                    self.output.extend(data);
                }
                Event::Output {
                    stream: Stream::Stderr,
                    data,
                    ..
                } => {
                    assert!(self.errors.len().saturating_add(data.len()) <= MAX_CAPTURE_BYTES);
                    self.errors.extend(data);
                }
                event => return Ok(event),
            }
        }
    }

    #[expect(
        clippy::panic,
        reason = "A failed native fixture or contract assertion must terminate the test immediately"
    )]
    fn initialize(&mut self, mode: &str, path: &Path, timeout_ms: Option<u64>, release_ms: Option<u64>) -> Identity {
        self.send(Command::Init {
            version: VERSION,
            execution_id: self.execution.clone(),
            argv: vec![
                env!("CARGO_BIN_EXE_supervisor-test-fixture").into(),
                mode.into(),
                path.to_string_lossy().into_owned(),
            ],
            env: workload_environment(BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())])),
            cwd: None,
            timeout_ms,
            release_timeout_ms: release_ms,
        });
        match self.next() {
            Event::Ready {
                helper,
                root,
                process_group,
                session,
                ..
            } => {
                assert_eq!(helper.pid, self.process.id());
                assert!(helper.start_time > 0 && root.start_time > 0);
                assert_eq!(process_group, root.pid as i32);
                assert_eq!(session, root.pid as i32);
                root
            }
            _ => panic!("helper must hold a pinned root"),
        }
    }

    fn release(&mut self) {
        self.send(Command::Release {
            execution_id: self.execution.clone(),
        });
        assert!(matches!(self.next(), Event::Released { .. }));
    }

    #[expect(
        clippy::expect_used,
        reason = "A failed native fixture or contract assertion must terminate the test immediately"
    )]
    fn signal(&mut self, signal: i32) {
        let request_id = self.next_signal;
        self.next_signal = request_id.checked_add(1).expect("test request sequence");
        self.send(Command::Signal {
            execution_id: self.execution.clone(),
            request_id,
            signal,
        });
        assert!(matches!(
            self.next(),
            Event::SignalResult { request_id: observed, .. } if observed == request_id
        ));
    }

    #[expect(
        clippy::panic,
        reason = "A failed native fixture or contract assertion must terminate the test immediately"
    )]
    fn absent(&mut self) -> Event {
        loop {
            match self.next() {
                event @ Event::FamilyAbsent { .. } => return event,
                Event::RootExited { .. } => {}
                Event::Error { .. } => {
                    panic!("successful family cleanup cannot contain uncertainty")
                }
                _ => panic!("unexpected family cleanup event"),
            }
        }
    }

    fn acknowledge(&mut self) {
        self.send(Command::Acknowledge {
            execution_id: self.execution.clone(),
        });
        self.wait();
    }

    #[expect(
        clippy::unwrap_used,
        reason = "A failed native fixture or contract assertion must terminate the test immediately"
    )]
    fn wait(&mut self) {
        let until = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.process.try_wait().unwrap() {
                assert!(status.success(), "helper exits successfully after owned absence");
                return;
            }
            assert!(Instant::now() < until, "bounded helper termination");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.input.take();
        let stopped = stop_helper(&mut self.process, Duration::from_millis(250));
        let complete = self.custody.settle();
        assert!(
            stopped && complete || std::thread::panicking(),
            "independent native workload teardown must complete"
        );
    }
}

struct Sentinel(Child, TestCustody);

impl Sentinel {
    #[expect(
        clippy::expect_used,
        reason = "A failed native fixture or contract assertion must terminate the test immediately"
    )]
    fn start() -> Self {
        let custody = TestCustody::enter();
        Self(
            Process::new("/bin/sleep").arg("30").spawn().expect("external sentinel"),
            custody,
        )
    }

    #[expect(
        clippy::unwrap_used,
        reason = "A failed native fixture or contract assertion must terminate the test immediately"
    )]
    fn assert_alive(&mut self) {
        assert!(self.0.try_wait().unwrap().is_none());
    }
}

impl Drop for Sentinel {
    fn drop(&mut self) {
        let _ = &self.1;
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[expect(
    clippy::unwrap_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn recorded(path: &Path) -> Identity {
    let until = Instant::now() + WAIT;
    loop {
        if let Ok(value) = std::fs::read_to_string(path) {
            let fields: Vec<_> = value.split_whitespace().collect();
            if let [pid, start_time] = fields.as_slice() {
                return Identity {
                    pid: pid.parse().unwrap(),
                    start_time: start_time.parse().unwrap(),
                };
            }
        }
        assert!(Instant::now() < until, "native child positive control");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[expect(
    clippy::unwrap_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn pin(identity: Identity) -> OwnedFd {
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, identity.pid as i32, 0) };
    assert!(raw >= 0, "pin exact native positive control");
    let descriptor = unsafe { OwnedFd::from_raw_fd(raw as i32) };
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", identity.pid)).unwrap();
    let fields: Vec<_> = stat[stat.rfind(')').unwrap() + 1..].split_whitespace().collect();
    assert_eq!(fields[19].parse::<u64>().unwrap(), identity.start_time);
    descriptor
}

fn assert_exited(descriptor: &OwnedFd) {
    let mut poll = libc::pollfd {
        fd: descriptor.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    assert_eq!(
        unsafe { libc::poll(&mut poll, 1, 0) },
        1,
        "terminal receipt requires an already exited child"
    );
    assert_ne!(poll.revents & libc::POLLIN, 0);
}

fn assert_dead(descriptor: &OwnedFd) {
    let mut poll = libc::pollfd {
        fd: descriptor.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    assert_eq!(
        unsafe { libc::poll(&mut poll, 1, WAIT.as_millis() as i32) },
        1,
        "exact native child must be dead"
    );
    assert_ne!(poll.revents & libc::POLLIN, 0);
}

#[test]
#[expect(
    clippy::unwrap_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn held_child_waits_for_matching_release_and_preserves_status_and_data() {
    let _custody = TestCustody::enter();
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("effect");
    let mut helper = Harness::start();
    helper.initialize("effect", &marker, None, None);
    helper.send(Command::Release {
        execution_id: ExecutionId::new("other").unwrap(),
    });
    assert!(matches!(
        helper.next(),
        Event::Error {
            code: ErrorCode::WrongExecution,
            uncertain: Certainty::Certain,
            ..
        }
    ));
    helper.send(Command::Status {
        execution_id: helper.execution.clone(),
    });
    assert!(matches!(helper.next(), Event::Status { phase: Phase::Held, .. }));
    assert!(!marker.exists());
    helper.release();
    assert!(matches!(
        helper.absent(),
        Event::FamilyAbsent {
            released: ReleaseState::Released,
            root_exit_code: Some(7),
            root_signal: None,
            timed_out: TimeoutState::WithinDeadline,
            canceled: Cancellation::Active,
            stdout_truncated: Truncation::Complete,
            stderr_truncated: Truncation::Complete,
            ..
        }
    ));
    assert!(marker.exists());
    assert!(helper.output.starts_with(b"ordinary stdout\n"));
    assert!(
        helper
            .output
            .windows(b"\"kind\":\"family_absent\"".len())
            .any(|bytes| bytes == b"\"kind\":\"family_absent\"")
    );
    assert_eq!(helper.errors, b"ordinary stderr\n");
    assert!(
        helper.process.try_wait().unwrap().is_none(),
        "anchor remains until acknowledgement"
    );
    helper.acknowledge();
}

#[test]
#[expect(
    clippy::unwrap_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn control_eof_before_release_never_executes_user_work() {
    let _custody = TestCustody::enter();
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("effect");
    let mut helper = Harness::start();
    let root = pin(helper.initialize("effect", &marker, None, None));
    helper.input.take();
    assert!(matches!(
        helper.absent(),
        Event::FamilyAbsent {
            released: ReleaseState::Held,
            root_exit_code: None,
            root_signal: None,
            canceled: Cancellation::Canceled,
            ..
        }
    ));
    assert_exited(&root);
    assert!(!marker.exists());
    helper.wait();
}

#[test]
#[expect(
    clippy::unwrap_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn held_cancellation_and_release_deadline_never_execute_user_work() {
    let _custody = TestCustody::enter();
    for timeout in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("effect");
        let mut helper = Harness::start();
        let identity = helper.initialize("effect", &marker, None, timeout.then_some(50));
        let root = (!timeout).then(|| pin(identity));
        if !timeout {
            helper.signal(libc::SIGKILL);
        }
        assert!(
            matches!(helper.absent(), Event::FamilyAbsent { released: ReleaseState::Held,
            root_exit_code: None, root_signal: None, timed_out, canceled: Cancellation::Canceled, .. } if bool::from(timed_out) == timeout)
        );
        if let Some(root) = root {
            assert_exited(&root);
        }
        assert!(!marker.exists());
        helper.acknowledge();
    }
}

/// The sealed artifact's guest-independent retirement probes: a pinned identity is proven only from the
/// kernel's own stat, and the family census retires exactly the marked processes it names.
#[test]
#[expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn sealed_pinned_identity_and_family_retirement_prove_only_what_the_kernel_shows() {
    // Without custody, a concurrent test settling its own would kill the marked process as a leftover
    // before the census could find it.
    let _custody = TestCustody::enter();
    fn run(args: &[&str]) -> std::process::Output {
        Process::new(env!("CARGO_BIN_EXE_sandbox-command-supervisor"))
            .args(args)
            .env_clear()
            .envs(coverage_environment())
            .output()
            .expect("run sealed retirement probe")
    }
    let start_of = |pid: u32| -> String {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        stat[stat.rfind(')').unwrap() + 1..]
            .split_whitespace()
            .nth(19)
            .unwrap()
            .to_owned()
    };
    let mut child = Process::new("/bin/sleep").arg("30").spawn().unwrap();
    let pid = child.id();
    let start = start_of(pid);
    let alive = run(&["--pinned-identity", &pid.to_string(), &start]);
    assert_eq!(alive.status.code(), Some(0));
    assert_eq!(alive.stdout, b"alive");
    let replaced = run(&["--pinned-identity", &pid.to_string(), "1"]);
    assert_eq!(replaced.stdout, b"gone");
    let missing = run(&["--pinned-identity", "4194303", "1"]);
    assert_eq!(missing.stdout, b"gone");
    let malformed = run(&["--pinned-identity", "0", "1"]);
    assert_eq!(malformed.status.code(), Some(43));
    child.kill().unwrap();
    child.wait().unwrap();
    let ended = run(&["--pinned-identity", &pid.to_string(), &start]);
    assert_eq!(ended.stdout, b"gone");

    let mut marked = Process::new("/bin/sleep")
        .arg("30")
        .env("TROGON_RETIRE_TEST", "marked-1")
        .spawn()
        .unwrap();
    let mut sentinel = Process::new("/bin/sleep").arg("30").spawn().unwrap();
    let retired = run(&["--retire-family", "9", "TROGON_RETIRE_TEST=marked-1", "1"]);
    // The census walks every process it can see, including other users' and other test binaries'
    // non-dumpable supervisors, so it may legitimately report the family unprovable (exit 5) even as it
    // retired the marked process; only a failure to retire (3) or nothing-matched (1) breaks this.
    assert!(
        matches!(retired.status.code(), Some(0 | 5)),
        "retirement: {:?}",
        String::from_utf8_lossy(&retired.stderr)
    );
    assert!(retired.stdout.is_empty());
    assert!(
        marked.try_wait().unwrap().is_some(),
        "marked process survived the sealed census"
    );
    assert!(
        sentinel.try_wait().unwrap().is_none(),
        "unmarked sentinel was killed by the sealed census"
    );
    sentinel.kill().unwrap();
    sentinel.wait().unwrap();

    // A family the guest already killed still proves absence: a converged census over a pinned token
    // with nothing left alive exits 0 with no survivors, instead of reporting nothing matched.
    let mut gone = Process::new("/bin/sleep").arg("30").spawn().unwrap();
    let gone_pid = gone.id();
    let gone_start = start_of(gone_pid);
    gone.kill().unwrap();
    gone.wait().unwrap();
    let retired_gone = run(&[
        "--retire-family",
        "9",
        "TROGON_RETIRE_TEST=never-present",
        "1",
        &format!("{gone_pid}:{gone_start}"),
    ]);
    assert!(
        matches!(retired_gone.status.code(), Some(0 | 5)),
        "already-killed family: {:?}",
        String::from_utf8_lossy(&retired_gone.stderr)
    );
    assert!(retired_gone.stdout.is_empty());
}

#[test]
#[expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::expect_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn adopted_descendants_are_reported_with_their_pinned_identities() {
    let _custody = TestCustody::enter();
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("escaped");
    let mut sentinel = Sentinel::start();
    let mut helper = Harness::start();
    helper.send(Command::Init {
        version: VERSION,
        execution_id: helper.execution.clone(),
        argv: vec![
            env!("CARGO_BIN_EXE_supervisor-test-fixture").into(),
            "escape".into(),
            marker.to_string_lossy().into_owned(),
        ],
        env: workload_environment(BTreeMap::new()),
        cwd: None,
        timeout_ms: None,
        release_timeout_ms: None,
    });
    let Event::Ready { root, .. } = helper.next() else {
        panic!("family reporting workload must be held before release");
    };
    helper.release();
    let escaped = recorded(&marker);
    let until = Instant::now() + WAIT;
    // The helper adopts the orphaned, session-escaping leaf as the family's subreaper and reports the family
    // it now holds with each member's pinned identity, so a holder that loses the helper can still retire
    // exactly the processes that left the observable family.
    let members = loop {
        let remaining = until.saturating_duration_since(Instant::now());
        let event = helper.events.recv_timeout(remaining).expect("bounded family report");
        match event {
            Event::Family { members, .. } if members.contains(&escaped) => break members,
            _ => {}
        }
        assert!(
            Instant::now() < until,
            "adoption must be reported with the adopted member"
        );
    };
    assert!(members.contains(&root), "the family report must name the root it holds");
    sentinel.assert_alive();
    helper.signal(libc::SIGKILL);
    assert!(
        matches!(helper.absent(), Event::FamilyAbsent { reaped_count, canceled: Cancellation::Canceled, .. } if reaped_count >= 2)
    );
    helper.acknowledge();
}

#[test]
#[expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn hard_cancel_reaps_double_forked_new_session_with_empty_environment_and_preserves_sentinel() {
    let _custody = TestCustody::enter();
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("escaped");
    let mut sentinel = Sentinel::start();
    let mut helper = Harness::start();
    helper.send(Command::Init {
        version: VERSION,
        execution_id: helper.execution.clone(),
        argv: vec![
            env!("CARGO_BIN_EXE_supervisor-test-fixture").into(),
            "escape".into(),
            marker.to_string_lossy().into_owned(),
        ],
        env: workload_environment(BTreeMap::new()),
        cwd: None,
        timeout_ms: None,
        release_timeout_ms: None,
    });
    let Event::Ready { root, .. } = helper.next() else {
        panic!("empty-environment workload must be held before release");
    };
    let root = pin(root);
    helper.release();
    let escaped = pin(recorded(&marker));
    sentinel.assert_alive();
    helper.signal(libc::SIGKILL);
    assert!(
        matches!(helper.absent(), Event::FamilyAbsent { released: ReleaseState::Released,
        root_signal: Some(libc::SIGKILL), canceled: Cancellation::Canceled, reaped_count, .. } if reaped_count >= 2)
    );
    assert_exited(&root);
    assert_exited(&escaped);
    sentinel.assert_alive();
    helper.acknowledge();
}

#[test]
#[expect(
    clippy::unwrap_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn clone_children_without_sigchld_are_included_in_absence() {
    let _custody = TestCustody::enter();
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("clone");
    let mut helper = Harness::start();
    helper.initialize("clone", &marker, None, None);
    helper.release();
    let child = pin(recorded(&marker));
    helper.signal(libc::SIGKILL);
    assert!(
        matches!(helper.absent(), Event::FamilyAbsent { reaped_count, canceled: Cancellation::Canceled, .. } if reaped_count >= 2)
    );
    assert_exited(&child);
    helper.acknowledge();
}

#[test]
#[expect(
    clippy::unwrap_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn exited_root_status_is_retained_until_escaped_family_is_absent() {
    let _custody = TestCustody::enter();
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("escaped");
    let mut helper = Harness::start();
    let root = pin(helper.initialize("escape-root-exits", &marker, None, None));
    helper.release();
    let child = pin(recorded(&marker));
    assert!(matches!(
        helper.next(),
        Event::RootExited {
            exit_code: Some(7),
            signal: None,
            ..
        }
    ));
    assert_exited(&root);
    helper.send(Command::Status {
        execution_id: helper.execution.clone(),
    });
    assert!(matches!(
        helper.next(),
        Event::Status {
            phase: Phase::Running,
            ..
        }
    ));
    helper.signal(libc::SIGKILL);
    assert!(
        matches!(helper.absent(), Event::FamilyAbsent { root_exit_code: Some(7), root_signal: None,
        reaped_count, .. } if reaped_count >= 2)
    );
    assert_exited(&child);
    helper.acknowledge();
}

#[test]
#[expect(
    clippy::unwrap_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn term_and_interrupt_preserve_genuine_success_exit() {
    let _custody = TestCustody::enter();
    for signal in [libc::SIGTERM, libc::SIGINT] {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("ready");
        let mut helper = Harness::start();
        helper.initialize("term", &marker, None, None);
        helper.release();
        let root = pin(recorded(&marker));
        helper.signal(signal);
        assert!(matches!(
            helper.absent(),
            Event::FamilyAbsent {
                root_exit_code: Some(0),
                root_signal: None,
                canceled: Cancellation::Active,
                ..
            }
        ));
        assert_exited(&root);
        helper.acknowledge();
    }
}

#[test]
#[expect(
    clippy::unwrap_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn graceful_root_exit_then_hard_escalation_keeps_original_status() {
    let _custody = TestCustody::enter();
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("escaped");
    let mut helper = Harness::start();
    helper.initialize("term-tree", &marker, None, None);
    helper.release();
    let child = pin(recorded(&marker));
    helper.signal(libc::SIGTERM);
    assert!(matches!(
        helper.next(),
        Event::RootExited {
            exit_code: Some(0),
            signal: None,
            ..
        }
    ));
    helper.signal(libc::SIGKILL);
    assert!(matches!(
        helper.absent(),
        Event::FamilyAbsent {
            root_exit_code: Some(0),
            root_signal: None,
            canceled: Cancellation::Canceled,
            ..
        }
    ));
    assert_exited(&child);
    helper.acknowledge();
}

#[test]
#[expect(
    clippy::unwrap_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn hard_cancel_during_fork_and_thread_churn_reaps_adopted_children() {
    let _custody = TestCustody::enter();
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("ready");
    let mut helper = Harness::start();
    helper.initialize("churn", &marker, None, None);
    helper.release();
    let root = pin(recorded(&marker));
    std::thread::sleep(Duration::from_millis(40));
    helper.signal(libc::SIGKILL);
    assert!(
        matches!(helper.absent(), Event::FamilyAbsent { reaped_count, canceled: Cancellation::Canceled, .. } if reaped_count >= 2)
    );
    assert_exited(&root);
    helper.acknowledge();
}

#[test]
#[expect(
    clippy::unwrap_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn command_deadline_uses_owned_family_drain() {
    let _custody = TestCustody::enter();
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("escaped");
    let mut helper = Harness::start();
    helper.initialize("escape", &marker, Some(500), None);
    helper.release();
    let child = pin(recorded(&marker));
    assert!(matches!(
        helper.absent(),
        Event::FamilyAbsent {
            timed_out: TimeoutState::TimedOut,
            canceled: Cancellation::Canceled,
            ..
        }
    ));
    assert_exited(&child);
    helper.acknowledge();
}

#[test]
#[expect(
    clippy::unwrap_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn completed_family_signal_is_a_noop() {
    let _custody = TestCustody::enter();
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("effect");
    let mut helper = Harness::start();
    helper.initialize("effect", &marker, None, None);
    helper.release();
    helper.absent();
    let request_id = 1;
    helper.send(Command::Signal {
        execution_id: helper.execution.clone(),
        request_id,
        signal: libc::SIGKILL,
    });
    assert!(matches!(helper.next(), Event::SignalResult {
        request_id: observed,
        signal: libc::SIGKILL,
        delivered: Delivery::NotDelivered,
        ..
    } if observed == request_id));
    assert!(matches!(
        helper.next(),
        Event::Status {
            phase: Phase::Absent,
            ..
        }
    ));
    helper.acknowledge();
}

#[test]
#[expect(
    clippy::panic,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn exec_failure_is_reported_before_terminal_absence_and_preserves_real_exit() {
    let _custody = TestCustody::enter();
    let mut helper = Harness::start();
    helper.send(Command::Init {
        version: VERSION,
        execution_id: helper.execution.clone(),
        argv: vec!["/sandbox-executable-that-does-not-exist".into()],
        env: BTreeMap::new(),
        cwd: None,
        timeout_ms: None,
        release_timeout_ms: None,
    });
    assert!(matches!(helper.next(), Event::Ready { .. }));
    helper.release();
    let mut exec_failed = false;
    loop {
        match helper.next() {
            Event::Error {
                code: ErrorCode::ExecFailed,
                uncertain: Certainty::Certain,
                ..
            } => {
                assert!(!exec_failed);
                exec_failed = true;
            }
            Event::RootExited {
                exit_code: Some(127),
                signal: None,
                ..
            } => {}
            Event::FamilyAbsent {
                root_exit_code: Some(127),
                root_signal: None,
                ..
            } => break,
            _ => panic!("exact executable failure contract"),
        }
    }
    assert!(exec_failed);
    helper.send(Command::Status {
        execution_id: helper.execution.clone(),
    });
    assert!(matches!(
        helper.next(),
        Event::Status {
            phase: Phase::Absent,
            ..
        }
    ));
    helper.acknowledge();
}

#[test]
#[expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn output_backpressure_cannot_prevent_control_eof_from_killing_root() {
    let _custody = TestCustody::enter();
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("flood");
    let execution = ExecutionId::new("backpressure").unwrap();
    let custody = FamilyCustody::enter();
    let mut command = Process::new(env!("CARGO_BIN_EXE_sandbox-command-supervisor"));
    command
        .args(["--execution-id", execution.as_str()])
        .env_clear()
        .envs(coverage_environment())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let pending = syscall_notifications::PendingListener::install(
        &mut command,
        syscall_notifications::Syscall::ControlWrite,
        syscall_notifications::Policy::observe(),
    )
    .unwrap();
    let process = command.spawn().unwrap();
    let mut child = BackpressureChild {
        process,
        input: None,
        output: None,
        custody,
    };
    let control_stall = pending
        .start_control_stall(child.process.stdout.as_ref().unwrap(), child.process.id())
        .unwrap();
    child.input = child.process.stdin.take();
    child.output = Some(ControlReader::new(child.process.stdout.take().unwrap()).unwrap());
    let handshake = Instant::now() + WAIT;
    assert!(matches!(
        child.output.as_mut().unwrap().next_until(handshake).unwrap(),
        Event::Hello { .. }
    ));
    write_command(
        child.input.as_mut().unwrap(),
        &Command::Init {
            version: VERSION,
            execution_id: execution.clone(),
            argv: vec![
                env!("CARGO_BIN_EXE_supervisor-test-fixture").into(),
                "flood".into(),
                marker.to_string_lossy().into_owned(),
            ],
            env: workload_environment(BTreeMap::new()),
            cwd: None,
            timeout_ms: None,
            release_timeout_ms: None,
        },
    )
    .unwrap();
    let root = match child.output.as_mut().unwrap().next_until(handshake).unwrap() {
        Event::Ready { root, .. } => pin(root),
        _ => panic!("native root is held"),
    };
    write_command(
        child.input.as_mut().unwrap(),
        &Command::Release {
            execution_id: execution.clone(),
        },
    )
    .unwrap();
    assert!(matches!(
        child.output.as_mut().unwrap().next_until(handshake).unwrap(),
        Event::Released { .. }
    ));
    recorded(&marker);
    control_stall.wait_until_stalled(Instant::now() + WAIT).unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    child.input.take();
    let absent = loop {
        let event = child.output.as_mut().unwrap().next_until(until).unwrap();
        if matches!(event, Event::FamilyAbsent { .. }) {
            break event;
        }
    };
    assert!(matches!(
        absent,
        Event::FamilyAbsent {
            canceled: Cancellation::Canceled,
            stdout_truncated: Truncation::Truncated,
            ..
        }
    ));
    assert_exited(&root);
    let until = Instant::now() + WAIT;
    loop {
        if let Some(status) = child.process.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if Instant::now() >= until {
            let _ = child.process.kill();
            let _ = child.process.wait();
            panic!("bounded helper exit");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    control_stall.finish().unwrap();
}

#[test]
#[expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn missing_kernel_prerequisites_refuse_probe() {
    let _custody = TestCustody::enter();
    for blocked in [
        libc::SYS_pidfd_open,
        libc::SYS_pidfd_send_signal,
        libc::SYS_prctl,
        libc::SYS_close_range,
    ] {
        let mut command = Process::new(env!("CARGO_BIN_EXE_sandbox-command-supervisor"));
        command.arg("--probe").env_clear().envs(coverage_environment());
        deny_syscall(&mut command, blocked);
        let result = command.output().expect("run prerequisite refusal control");
        assert_eq!(result.status.code(), Some(78));
        assert!(matches!(
            read_event(&mut result.stdout.as_slice()).unwrap(),
            Some(Event::Probe {
                supported: PlatformSupport::Unsupported,
                ..
            })
        ));
    }
}

#[test]
#[expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "A failed native fixture or contract assertion must terminate the test immediately"
)]
fn native_signal_request_retries_do_not_repeat_effects_or_change_signal() {
    let _custody = TestCustody::enter();
    fn signal(helper: &mut Harness, request_id: u64, signal: i32) -> Event {
        helper.send(Command::Signal {
            execution_id: helper.execution.clone(),
            request_id,
            signal,
        });
        helper.next()
    }

    fn delivered(event: &Event, expected_id: u64, expected_signal: i32) -> bool {
        matches!(event, Event::SignalResult { request_id, signal, delivered: Delivery::Delivered, .. }
            if *request_id == expected_id && *signal == expected_signal)
    }

    fn rejected(event: &Event) -> bool {
        matches!(
            event,
            Event::Error {
                code: ErrorCode::InvalidCommand,
                uncertain: Certainty::Certain,
                ..
            }
        )
    }

    fn count(path: &Path) -> usize {
        std::fs::read(path).map(|bytes| bytes.len()).unwrap_or(0)
    }

    fn wait_count(path: &Path, minimum: usize) -> bool {
        let until = Instant::now() + WAIT;
        while count(path) < minimum && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        count(path) >= minimum
    }

    let directory = tempfile::tempdir().unwrap();
    let first_receipt = directory.path().join("usr1");
    let second_receipt = directory.path().join("usr2");
    let ready = directory.path().join("ready");
    let release = directory.path().join("release");
    let mut sentinel = Sentinel::start();
    let sentinel_pid = sentinel.0.id();
    let sentinel_stat = std::fs::read_to_string(format!("/proc/{sentinel_pid}/stat")).unwrap();
    let (_, sentinel_fields) = sentinel_stat.rsplit_once(')').unwrap();
    let sentinel_identity = pin(Identity {
        pid: sentinel_pid,
        start_time: sentinel_fields.split_whitespace().nth(19).unwrap().parse().unwrap(),
    });
    let mut command = Process::new(env!("CARGO_BIN_EXE_sandbox-command-supervisor"));
    let pending = syscall_notifications::PendingListener::install(
        &mut command,
        syscall_notifications::Syscall::SignalSend,
        syscall_notifications::Policy::observe(),
    )
    .unwrap();
    let mut helper = Harness::start_command(command);
    let listener = pending.start().unwrap();
    helper.send(Command::Init {
        version: VERSION,
        execution_id: helper.execution.clone(),
        argv: vec![
            "/bin/sh".into(),
            "-c".into(),
            "trap 'printf A >> \"$1\"' USR1; trap 'printf B >> \"$2\"' USR2; printf 'signal replay stdout\\n'; printf 'signal replay stderr\\n' >&2; printf ready > \"$3\"; while [ ! -f \"$4\" ]; do :; done; exit 7".into(),
            "sh".into(),
            first_receipt.to_string_lossy().into_owned(),
            second_receipt.to_string_lossy().into_owned(),
            ready.to_string_lossy().into_owned(),
            release.to_string_lossy().into_owned(),
        ],
        env: workload_environment(BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())])),
        cwd: None,
        timeout_ms: None,
        release_timeout_ms: None,
    });
    let root = match helper.next() {
        Event::Ready { root, .. } => pin(root),
        _ => panic!("signal replay fixture requires a held native root"),
    };
    helper.release();
    let until = Instant::now() + WAIT;
    while !ready.exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    let root_ready = ready.exists();
    let sentinel_before = sentinel.0.try_wait().unwrap().is_none();
    let first = signal(&mut helper, 41, libc::SIGUSR1);
    let first_effect = wait_count(&first_receipt, 1);
    let duplicate = signal(&mut helper, 41, libc::SIGUSR1);
    let collision = signal(&mut helper, 41, libc::SIGUSR2);
    let before_fresh = count(&first_receipt);
    let fresh = signal(&mut helper, 1007, libc::SIGUSR1);
    let fresh_effect = wait_count(&first_receipt, before_fresh + 1);
    let stale = signal(&mut helper, 41, libc::SIGUSR1);
    let fresh_duplicate = signal(&mut helper, 1007, libc::SIGUSR1);
    helper.send(Command::Signal {
        execution_id: ExecutionId::new("foreign-execution").unwrap(),
        request_id: 9000,
        signal: libc::SIGUSR2,
    });
    let foreign = helper.next();
    let before_forward = count(&second_receipt);
    let forward = signal(&mut helper, 1008, libc::SIGUSR2);
    let forward_effect = wait_count(&second_receipt, before_forward + 1);
    let released = std::fs::write(&release, b"release").is_ok();
    let absence = helper.absent();
    assert_exited(&root);
    let usr1_effects = count(&first_receipt);
    let usr2_effects = count(&second_receipt);
    let output_preserved = helper.output == b"signal replay stdout\n" && helper.errors == b"signal replay stderr\n";
    helper.acknowledge();
    let report = listener.finish().unwrap();
    let sentinel_after = sentinel.0.try_wait().unwrap().is_none();
    drop(sentinel);
    assert_dead(&sentinel_identity);

    assert!(released, "the owned native fixture must be released for cleanup");
    assert!(
        sentinel_before && sentinel_after,
        "native signal retries must preserve the independent sentinel"
    );
    assert!(
        matches!(
            absence,
            Event::FamilyAbsent {
                released: ReleaseState::Released,
                root_exit_code: Some(7),
                root_signal: None,
                timed_out: TimeoutState::WithinDeadline,
                canceled: Cancellation::Active,
                ..
            }
        ),
        "native cleanup must retain genuine user completion"
    );
    assert!(
        root_ready && first_effect && fresh_effect && forward_effect,
        "fresh nonconsecutive signal requests require real native effect controls"
    );
    assert!(
        delivered(&first, 41, libc::SIGUSR1)
            && delivered(&fresh, 1007, libc::SIGUSR1)
            && delivered(&forward, 1008, libc::SIGUSR2),
        "monotonic signal request IDs need not start at one or be consecutive"
    );
    assert!(
        delivered(&duplicate, 41, libc::SIGUSR1) && delivered(&fresh_duplicate, 1007, libc::SIGUSR1),
        "an identical retry must replay the original signal result"
    );
    assert!(
        rejected(&collision),
        "reusing a request ID with a foreign signal must be refused"
    );
    assert!(rejected(&stale), "an older request ID must not deliver another signal");
    assert!(
        matches!(
            foreign,
            Event::Error {
                code: ErrorCode::WrongExecution,
                uncertain: Certainty::Certain,
                ..
            }
        ),
        "foreign execution requests must be refused before changing request custody"
    );
    assert_eq!(
        report.signal_sends,
        BTreeMap::new(),
        "soft signals retain one pinned target per process"
    );
    assert_eq!(
        report.pidfd_sends,
        BTreeMap::from([(libc::SIGUSR1, 2), (libc::SIGUSR2, 1)]),
        "identical, stale, colliding and foreign requests must not repeat a kernel signal send"
    );
    assert_eq!(report.continued, 3);
    assert_eq!(report.refused, 0);
    assert_eq!(
        usr1_effects, 2,
        "identical and stale retries must not repeat a nonterminal native effect"
    );
    assert_eq!(
        usr2_effects, 1,
        "a request-ID collision must not deliver the foreign signal"
    );
    assert!(output_preserved, "request custody must preserve ordinary native output");
}

#[path = "native_contract/overflow_tests.rs"]
mod overflow_tests;

#[path = "native_contract/fixture_tests.rs"]
mod fixture_tests;

#[path = "native_contract/syscall_notifications/mod.rs"]
mod syscall_notifications;

fn coverage_environment() -> BTreeMap<std::ffi::OsString, std::ffi::OsString> {
    #[cfg(coverage)]
    {
        trogon_std::env::SystemEnv
            .var_os("LLVM_PROFILE_FILE")
            .map(|path| {
                let path = if trogon_std::env::SystemEnv.var_os("RUST_COVERAGE_CONTINUOUS").as_deref()
                    == Some(std::ffi::OsStr::new("1"))
                {
                    std::path::PathBuf::from(path)
                        .with_file_name(format!("supervisor-{}-%p%c.profraw", std::process::id()))
                        .into_os_string()
                } else {
                    path
                };
                BTreeMap::from([("LLVM_PROFILE_FILE".into(), path)])
            })
            .unwrap_or_default()
    }
    #[cfg(not(coverage))]
    BTreeMap::new()
}

fn workload_environment(mut environment: BTreeMap<String, String>) -> BTreeMap<String, String> {
    for (key, value) in coverage_environment() {
        if let (Ok(key), Ok(value)) = (key.into_string(), value.into_string()) {
            environment.insert(key, value);
        }
    }
    environment
}

#[test]
fn legacy_fixture_profiling_preserves_exact_application_output() -> Result<(), Box<dyn std::error::Error>> {
    let _custody = TestCustody::enter();
    let directory = tempfile::tempdir()?;
    let marker = directory.path().join("effect");
    let mut command = Process::new(env!("CARGO_BIN_EXE_supervisor-test-fixture"));
    command.arg("effect").arg(&marker).env_clear();
    #[cfg(coverage)]
    if let Some(profile) = trogon_std::env::SystemEnv.var_os("LLVM_PROFILE_FILE") {
        command.env(
            "LLVM_PROFILE_FILE",
            std::path::PathBuf::from(profile)
                .with_file_name(format!("legacy-fixture-{}-%p-%m.profraw", std::process::id())),
        );
    }
    let output = command.output()?;
    assert_eq!(output.status.code(), Some(7));
    assert!(marker.exists());
    assert_eq!(
        output.stdout,
        b"ordinary stdout\n{\"kind\":\"family_absent\",\"execution_id\":\"contract\"}\n"
    );
    assert_eq!(output.stderr, b"ordinary stderr\n");
    Ok(())
}

#[test]
fn path_resolution_uses_the_explicit_child_environment_and_working_directory() -> Result<(), Box<dyn std::error::Error>>
{
    let _custody = TestCustody::enter();
    let directory = tempfile::tempdir()?;
    let executable = directory.path().join("run");
    std::fs::write(&executable, b"#!/bin/sh\nprintf 'child:%s' \"$TOKEN\"\n")?;
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700))?;
    for path in [
        String::new(),
        ".".into(),
        directory.path().to_string_lossy().into_owned(),
    ] {
        let mut helper = Harness::start();
        helper.send(Command::Init {
            version: VERSION,
            execution_id: helper.execution.clone(),
            argv: vec!["run".into()],
            env: workload_environment(BTreeMap::from([
                ("PATH".into(), path),
                ("TOKEN".into(), "explicit".into()),
            ])),
            cwd: Some(directory.path().to_string_lossy().into_owned()),
            timeout_ms: None,
            release_timeout_ms: None,
        });
        assert!(matches!(helper.next(), Event::Ready { .. }));
        helper.release();
        assert!(matches!(
            helper.absent(),
            Event::FamilyAbsent {
                root_exit_code: Some(0),
                canceled: Cancellation::Active,
                ..
            }
        ));
        assert_eq!(helper.output, b"child:explicit");
        helper.acknowledge();
    }
    let mut helper = Harness::start();
    helper.send(Command::Init {
        version: VERSION,
        execution_id: helper.execution.clone(),
        argv: vec!["true".into()],
        env: BTreeMap::new(),
        cwd: Some(".".into()),
        timeout_ms: None,
        release_timeout_ms: None,
    });
    assert!(matches!(helper.next(), Event::Ready { .. }));
    helper.release();
    assert!(matches!(
        helper.absent(),
        Event::FamilyAbsent {
            root_exit_code: Some(0),
            ..
        }
    ));
    helper.acknowledge();
    Ok(())
}

#[test]
fn malformed_frames_and_wrong_phase_commands_leave_the_control_channel_usable() -> Result<(), Box<dyn std::error::Error>>
{
    let _custody = TestCustody::enter();
    let mut helper = Harness::start();
    for bytes in [
        b"not-json\n".to_vec(),
        [
            vec![b'x'; sandbox_command_supervisor::protocol::MAX_FRAME_BYTES + 10],
            vec![b'\n'],
        ]
        .concat(),
    ] {
        write_control_until(
            helper
                .input
                .as_mut()
                .ok_or_else(|| std::io::Error::other("open control"))?,
            &bytes,
            Instant::now() + WAIT,
        )?;
        assert!(matches!(
            helper.next(),
            Event::Error {
                code: ErrorCode::InvalidFrame,
                uncertain: Certainty::Certain,
                ..
            }
        ));
    }
    for command in [
        Command::Release {
            execution_id: helper.execution.clone(),
        },
        Command::Acknowledge {
            execution_id: helper.execution.clone(),
        },
        Command::Signal {
            execution_id: helper.execution.clone(),
            request_id: 1,
            signal: libc::SIGTERM,
        },
    ] {
        helper.send(command);
        assert!(matches!(
            helper.next(),
            Event::Error {
                code: ErrorCode::WrongPhase,
                uncertain: Certainty::Certain,
                ..
            }
        ));
    }
    helper.send(Command::Status {
        execution_id: helper.execution.clone(),
    });
    assert!(matches!(
        helper.next(),
        Event::Status {
            phase: Phase::AwaitingInit,
            ..
        }
    ));
    helper.input.take();
    helper.wait();
    Ok(())
}

#[test]
fn unavailable_working_directory_refuses_launch_and_reaps_the_setup_child() -> Result<(), Box<dyn std::error::Error>> {
    let _custody = TestCustody::enter();
    let directory = tempfile::tempdir()?;
    let marker = directory.path().join("effect");
    let mut helper = Harness::start();
    helper.send(Command::Init {
        version: VERSION,
        execution_id: helper.execution.clone(),
        argv: vec![
            env!("CARGO_BIN_EXE_supervisor-test-fixture").into(),
            "effect".into(),
            marker.to_string_lossy().into_owned(),
        ],
        env: workload_environment(BTreeMap::new()),
        cwd: Some(directory.path().join("absent").to_string_lossy().into_owned()),
        timeout_ms: None,
        release_timeout_ms: None,
    });
    assert!(matches!(
        helper.next(),
        Event::Error {
            code: ErrorCode::SetupFailed,
            uncertain: Certainty::Uncertain,
            ..
        }
    ));
    assert!(
        matches!(helper.absent(), Event::FamilyAbsent { released: ReleaseState::Held, canceled: Cancellation::Canceled, reaped_count, .. } if reaped_count >= 1)
    );
    assert!(!marker.exists());
    helper.acknowledge();
    Ok(())
}

#[test]
fn native_probe_and_cli_argument_statuses_match_the_wire_contract() -> Result<(), Box<dyn std::error::Error>> {
    let _custody = TestCustody::enter();
    let output = Process::new(env!("CARGO_BIN_EXE_sandbox-command-supervisor"))
        .arg("--probe")
        .env_clear()
        .envs(coverage_environment())
        .output()?;
    assert!(output.status.success());
    assert!(matches!(
        read_event(&mut output.stdout.as_slice())?,
        Some(Event::Probe {
            supported: PlatformSupport::Supported,
            version: VERSION,
            ..
        })
    ));
    for args in [Vec::<&str>::new(), vec!["--unknown"], vec!["--execution-id", ""]] {
        let output = Process::new(env!("CARGO_BIN_EXE_sandbox-command-supervisor"))
            .args(args)
            .env_clear()
            .envs(coverage_environment())
            .output()?;
        assert_eq!(output.status.code(), Some(64));
        assert!(output.stdout.is_empty());
    }
    Ok(())
}

#[test]
fn native_capabilities_report_matches_the_proc_status_of_the_reporting_process()
-> Result<(), Box<dyn std::error::Error>> {
    let _custody = TestCustody::enter();
    let output = Process::new(env!("CARGO_BIN_EXE_sandbox-command-supervisor"))
        .arg("--capabilities")
        .env_clear()
        .envs(coverage_environment())
        .output()?;
    assert!(output.status.success(), "capability report exited with failure");
    assert!(output.stderr.is_empty(), "capability report wrote to stderr");
    let reported: sandbox_command_supervisor::ProcessCapabilities = serde_json::from_slice(output.stdout.trim_ascii())?;
    // The child is a plain fork and exec of this process, so it holds the same capability state
    // procfs reports here.
    let expected =
        sandbox_command_supervisor::capabilities::parse_status(&std::fs::read_to_string("/proc/self/status")?)
            .ok_or("test process capability masks are missing or wider than expected")?;
    assert_eq!(reported, expected);
    Ok(())
}

fn deny_syscall(command: &mut Process, blocked: libc::c_long) {
    unsafe {
        command.pre_exec(move || {
            let mut filter = [
                libc::sock_filter {
                    code: (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16,
                    jt: 0,
                    jf: 0,
                    k: 0,
                },
                libc::sock_filter {
                    code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
                    jt: 0,
                    jf: 1,
                    k: blocked as u32,
                },
                libc::sock_filter {
                    code: (libc::BPF_RET | libc::BPF_K) as u16,
                    jt: 0,
                    jf: 0,
                    k: libc::SECCOMP_RET_ERRNO | libc::EPERM as u32,
                },
                libc::sock_filter {
                    code: (libc::BPF_RET | libc::BPF_K) as u16,
                    jt: 0,
                    jf: 0,
                    k: libc::SECCOMP_RET_ALLOW,
                },
            ];
            let program = libc::sock_fprog {
                len: filter.len() as u16,
                filter: filter.as_mut_ptr(),
            };
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) < 0
                || libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &program) < 0
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[test]
fn refused_pipe_fork_and_session_syscalls_preserve_owned_cleanup_and_never_exec()
-> Result<(), Box<dyn std::error::Error>> {
    let _custody = TestCustody::enter();
    for (blocked, expected, minimum_reaped) in [
        (libc::SYS_pipe2, ErrorCode::IoFailure, 0),
        (libc::SYS_setsid, ErrorCode::SetupFailed, 1),
    ] {
        let directory = tempfile::tempdir()?;
        let marker = directory.path().join("effect");
        let mut command = Process::new(env!("CARGO_BIN_EXE_sandbox-command-supervisor"));
        deny_syscall(&mut command, blocked);
        let mut helper = Harness::start_command(command);
        helper.send(Command::Init {
            version: VERSION,
            execution_id: helper.execution.clone(),
            argv: vec![
                env!("CARGO_BIN_EXE_supervisor-test-fixture").into(),
                "effect".into(),
                marker.to_string_lossy().into_owned(),
            ],
            env: workload_environment(BTreeMap::new()),
            cwd: None,
            timeout_ms: None,
            release_timeout_ms: None,
        });
        assert!(
            matches!(helper.next(), Event::Error { code, uncertain: Certainty::Uncertain, .. } if code == expected)
        );
        assert!(
            matches!(helper.absent(), Event::FamilyAbsent { released: ReleaseState::Held, canceled: Cancellation::Canceled, reaped_count, .. } if reaped_count >= minimum_reaped)
        );
        assert!(!marker.exists());
        helper.acknowledge();
    }
    Ok(())
}

#[test]
fn refused_spawn_fork_preserves_owned_cleanup_and_never_exec() -> Result<(), Box<dyn std::error::Error>> {
    let _custody = TestCustody::enter();
    let directory = tempfile::tempdir()?;
    let marker = directory.path().join("effect");
    let mut command = Process::new(env!("CARGO_BIN_EXE_sandbox-command-supervisor"));
    // The probe's visibility fork is allowed; the root's spawn fork is refused.
    let pending = syscall_notifications::PendingListener::install(
        &mut command,
        syscall_notifications::Syscall::Fork,
        syscall_notifications::Policy::reject_after(1, libc::EPERM),
    )?;
    let mut helper = Harness::spawn_command(command);
    let listener = pending.start()?;
    assert!(matches!(helper.next(), Event::Hello { version: VERSION, .. }));
    helper.send(Command::Init {
        version: VERSION,
        execution_id: helper.execution.clone(),
        argv: vec![
            env!("CARGO_BIN_EXE_supervisor-test-fixture").into(),
            "effect".into(),
            marker.to_string_lossy().into_owned(),
        ],
        env: workload_environment(BTreeMap::new()),
        cwd: None,
        timeout_ms: None,
        release_timeout_ms: None,
    });
    assert!(matches!(
        helper.next(),
        Event::Error {
            code: ErrorCode::SetupFailed,
            uncertain: Certainty::Uncertain,
            ..
        }
    ));
    assert!(matches!(
        helper.absent(),
        Event::FamilyAbsent {
            released: ReleaseState::Held,
            canceled: Cancellation::Canceled,
            ..
        }
    ));
    assert!(!marker.exists());
    helper.acknowledge();
    let report = listener.finish()?;
    assert_eq!(report.continued, 1);
    assert_eq!(report.refused, 1);
    Ok(())
}

#[test]
fn unavailable_process_creation_refuses_startup_before_hello() -> Result<(), Box<dyn std::error::Error>> {
    let _custody = TestCustody::enter();
    let mut command = Process::new(env!("CARGO_BIN_EXE_sandbox-command-supervisor"));
    command
        .args(["--execution-id", "contract"])
        .env_clear()
        .envs(coverage_environment());
    deny_syscall(&mut command, libc::SYS_clone);
    let output = command.output()?;
    assert_eq!(output.status.code(), Some(78));
    assert!(matches!(
        read_event(&mut output.stdout.as_slice())?,
        Some(Event::Error {
            code: ErrorCode::KernelPrerequisite,
            uncertain: Certainty::Certain,
            ..
        })
    ));
    Ok(())
}

#[test]
fn unavailable_nonblocking_io_refuses_startup_before_hello() -> Result<(), Box<dyn std::error::Error>> {
    let _custody = TestCustody::enter();
    let mut command = Process::new(env!("CARGO_BIN_EXE_sandbox-command-supervisor"));
    command
        .args(["--execution-id", "contract"])
        .env_clear()
        .envs(coverage_environment());
    deny_syscall(&mut command, libc::SYS_fcntl);
    let output = command.output()?;
    assert_eq!(output.status.code(), Some(78));
    assert!(matches!(
        read_event(&mut output.stdout.as_slice())?,
        Some(Event::Error {
            code: ErrorCode::IoFailure,
            uncertain: Certainty::Certain,
            ..
        })
    ));
    Ok(())
}

#[path = "native_contract/launch_review_tests.rs"]
mod launch_review_tests;

#[test]
fn continuous_output_cannot_restart_the_control_wait_deadline() -> Result<(), Box<dyn std::error::Error>> {
    let _custody = TestCustody::enter();
    let custody = FamilyCustody::enter();
    let process = Process::new("/bin/sleep").arg("30").spawn()?;
    let (sender, events) = std::sync::mpsc::channel();
    let execution = ExecutionId::new("deadline-contract")?;
    let mut harness = Harness {
        process,
        input: None,
        events,
        execution: execution.clone(),
        output: Vec::new(),
        errors: Vec::new(),
        next_signal: 1,
        custody,
    };
    let producer = std::thread::spawn(move || {
        for _ in 0..10 {
            if sender
                .send(Event::Output {
                    execution_id: execution.clone(),
                    stream: Stream::Stdout,
                    data: b"x".to_vec(),
                })
                .is_err()
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = sender.send(Event::Status {
            execution_id: execution,
            phase: Phase::Running,
        });
    });
    let result = harness.receive_control(Duration::from_millis(100));
    producer
        .join()
        .map_err(|_| std::io::Error::other("output producer panicked"))?;
    assert!(matches!(result, Err(std::sync::mpsc::RecvTimeoutError::Timeout)));
    assert!(!harness.output.is_empty());
    Ok(())
}

struct ControlReader {
    output: std::process::ChildStdout,
    buffered: Vec<u8>,
}

impl ControlReader {
    fn new(output: std::process::ChildStdout) -> std::io::Result<Self> {
        let flags = unsafe { libc::fcntl(output.as_raw_fd(), libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(output.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self {
            output,
            buffered: Vec::new(),
        })
    }

    fn next_until(&mut self, deadline: Instant) -> Result<Event, Box<dyn std::error::Error>> {
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::TimedOut))?;
            if let Some(end) = self.buffered.iter().position(|byte| *byte == b'\n') {
                if end + 1 > sandbox_command_supervisor::protocol::MAX_FRAME_BYTES {
                    return Err(sandbox_command_supervisor::ProtocolError::OversizedFrame.into());
                }
                let tail = self.buffered.split_off(end + 1);
                let mut frame = std::mem::replace(&mut self.buffered, tail);
                frame.pop();
                return Ok(sandbox_command_supervisor::protocol::decode_event(&frame)?.into_wire());
            }
            if self.buffered.len() >= sandbox_command_supervisor::protocol::MAX_FRAME_BYTES {
                return Err(sandbox_command_supervisor::ProtocolError::OversizedFrame.into());
            }
            let mut bytes = [0; 8192];
            match self.output.read(&mut bytes) {
                Ok(0) => return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into()),
                Ok(count) => {
                    self.buffered.extend_from_slice(&bytes[..count]);
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    let mut descriptor = libc::pollfd {
                        fd: self.output.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    let timeout = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
                    if unsafe { libc::poll(&mut descriptor, 1, timeout) } < 0
                        && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
                    {
                        return Err(std::io::Error::last_os_error().into());
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
}

struct BackpressureChild {
    process: Child,
    input: Option<ChildStdin>,
    output: Option<ControlReader>,
    custody: FamilyCustody,
}

impl Drop for BackpressureChild {
    fn drop(&mut self) {
        self.input.take();
        let stopped = stop_helper(&mut self.process, Duration::from_millis(250));
        let complete = self.custody.settle();
        assert!(
            stopped && complete || std::thread::panicking(),
            "backpressure workload teardown must complete"
        );
    }
}

#[test]
fn partial_control_frame_cannot_block_the_backpressure_handshake() -> Result<(), Box<dyn std::error::Error>> {
    let _custody = TestCustody::enter();
    let custody = FamilyCustody::enter();
    let process = Process::new("/bin/sh")
        .args(["-c", "printf '{'; read -r line"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut child = BackpressureChild {
        process,
        input: None,
        output: None,
        custody,
    };
    child.input = child.process.stdin.take();
    child.output = Some(ControlReader::new(
        child
            .process
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("control pipe"))?,
    )?);
    let result = child
        .output
        .as_mut()
        .ok_or_else(|| std::io::Error::other("control reader"))?
        .next_until(Instant::now() + Duration::from_millis(50));
    assert!(matches!(result, Err(error) if error.downcast_ref::<std::io::Error>()
        .is_some_and(|error| error.kind() == std::io::ErrorKind::TimedOut)));
    Ok(())
}

#[path = "native_contract/custody.rs"]
mod custody;
use custody::{FamilyCustody, TestCustody};

#[path = "native_contract/harness_regression_tests.rs"]
mod harness_regression_tests;

#[path = "native_contract/signal_dispatch_tests.rs"]
mod signal_dispatch_tests;

#[path = "native_contract/retirement_exec_tests.rs"]
mod retirement_exec_tests;

fn write_control_until(input: &mut ChildStdin, mut bytes: &[u8], deadline: Instant) -> std::io::Result<()> {
    let flags = unsafe { libc::fcntl(input.as_raw_fd(), libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(input.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    while !bytes.is_empty() {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::TimedOut))?;
        match input.write(bytes) {
            Ok(0) => return Err(std::io::Error::from(std::io::ErrorKind::WriteZero)),
            Ok(count) => bytes = &bytes[count..],
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                let mut poll = libc::pollfd {
                    fd: input.as_raw_fd(),
                    events: libc::POLLOUT,
                    revents: 0,
                };
                let result =
                    unsafe { libc::poll(&mut poll, 1, remaining.as_millis().clamp(1, i32::MAX as u128) as i32) };
                if result < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                    return Err(std::io::Error::last_os_error());
                }
                if poll.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                    return Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe));
                }
            }
            Err(error) => return Err(error),
        }
    }
    if Instant::now() >= deadline {
        return Err(std::io::Error::from(std::io::ErrorKind::TimedOut));
    }
    Ok(())
}

fn stop_helper(process: &mut Child, grace: Duration) -> bool {
    let until = Instant::now() + grace;
    loop {
        match process.try_wait() {
            Ok(Some(_)) => return true,
            Err(_) => return false,
            Ok(None) => {}
        }
        if Instant::now() >= until {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let _ = process.kill();
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        match process.try_wait() {
            Ok(Some(_)) => return true,
            Err(_) => return false,
            Ok(None) => {}
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}
