use std::collections::VecDeque;
use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::background_process::BackgroundProcessError;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem};
use trogonai_harness_host::private_listener::{PrivateConnection, PrivateListener};
use trogonai_harness_host::private_root::memory::MemoryPrivateRoots;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::process::{Command, ExitStatus, ProcessError, ProcessOutput};
use trogonai_harness_host::trace::{CapturingTraceSink, Tracer};
use trogonai_harness_host::{MapEnvironment, NoEnvironment};
use trogonai_harness_types::process_token::ProcessInstanceToken;

use super::super::manifest::ManifestWire;
use super::*;

const IDENTITY: &str = "0123456789abcdef0123456789abcdef";
const SOCKET_PARENT: &str = "/run/trogonai";
const SOCKET_PATH: &str = "/run/trogonai/tmux.sock";

fn paths() -> Paths {
    Paths::init("/var/lib/trogonai", "/run/trogonai", IDENTITY).expect("a well-formed identity")
}

fn token(text: &str) -> ProcessInstanceToken {
    text.parse().expect("a well-formed token")
}

fn status_line(pane_id: &str, pane_pid: &str, dead: bool) -> String {
    [
        "trogonai-0123456789abcdef0123456789abcdef",
        "terminal",
        pane_id,
        pane_pid,
        if dead { "1" } else { "0" },
        "",
        "80",
        "24",
        "0",
        "0",
        "1",
        "block",
        "0",
        "0",
        "0",
        "1",
        "0",
        "0",
        "0",
        "0",
        "0",
        "0",
    ]
    .join("|")
}

fn manifest_evidence(pane_id: &str, pane_pid: &str, process_token: &str) -> OwnerEvidence {
    OwnerEvidence::Manifest(ManifestWire {
        schema_version: 1,
        backend_identity: IDENTITY.to_owned(),
        session_name: format!("trogonai-{IDENTITY}"),
        pane_id: pane_id.to_owned(),
        pane_pid: pane_pid.to_owned(),
        pane_process_token: process_token.to_owned(),
    })
}

fn identity_evidence(pid: &str, process_token: &str) -> OwnerEvidence {
    OwnerEvidence::ProcessIdentity(AuthenticatedProcessIdentity {
        pid: pid.to_owned(),
        process_token: process_token.to_owned(),
    })
}

fn roots_with_socket(mode: Mode) -> MemoryPrivateRoots {
    let run = MemoryPrivateDir::new();
    run.put_socket("tmux.sock", mode);
    MemoryPrivateRoots::new().with_root(SOCKET_PARENT, run)
}

fn empty_roots() -> MemoryPrivateRoots {
    let run = MemoryPrivateDir::new();
    MemoryPrivateRoots::new().with_root(SOCKET_PARENT, run)
}

struct Scripted {
    replies: Mutex<VecDeque<Result<ProcessOutput, ProcessError>>>,
}

impl Scripted {
    fn new(replies: Vec<Result<ProcessOutput, ProcessError>>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
        }
    }

    fn wrote(stdout: &str) -> Result<ProcessOutput, ProcessError> {
        Ok(ProcessOutput {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: ExitStatus::Code(0),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        })
    }

    fn ended(status: ExitStatus, stdout: &str) -> Result<ProcessOutput, ProcessError> {
        Ok(ProcessOutput {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status,
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        })
    }
}

#[async_trait]
impl ProcessSpawn for Scripted {
    async fn run(&self, _command: Command) -> Result<ProcessOutput, ProcessError> {
        self.replies
            .lock()
            .expect("a test lock is never poisoned")
            .pop_front()
            .unwrap_or_else(|| Err(ProcessError::SpawnFailed("the script ran out".to_owned())))
    }
}

struct Capturing(Result<ProcessInstanceToken, BackgroundProcessError>);

impl BackgroundProcesses for Capturing {
    fn capture_token(&self, _pid: &str) -> Result<ProcessInstanceToken, BackgroundProcessError> {
        self.0.clone()
    }
}

struct FixedListening(Result<bool, PrivateListenerError>);

#[async_trait]
impl PrivateListeners for FixedListening {
    async fn bind(&self, _path: &Path) -> Result<Box<dyn PrivateListener>, PrivateListenerError> {
        Err(PrivateListenerError::Unsupported)
    }

    async fn is_listening(&self, _path: &Path) -> Result<bool, PrivateListenerError> {
        self.0.clone()
    }

    async fn connect(
        &self,
        _path: &Path,
        _within: Duration,
    ) -> Result<Box<dyn PrivateConnection>, PrivateListenerError> {
        Err(PrivateListenerError::Unsupported)
    }
}

#[test]
fn a_socket_nothing_created_is_reported_absent_rather_than_an_error() {
    let roots = empty_roots();

    let present = block_on(private_socket_exists(&roots, SOCKET_PATH)).expect("a missing leaf is not an error");

    assert!(!present);
}

#[test]
fn a_socket_whose_parent_directory_was_never_registered_is_reported_absent() {
    let roots = MemoryPrivateRoots::new();

    let present =
        block_on(private_socket_exists(&roots, SOCKET_PATH)).expect("a missing parent directory is not an error");

    assert!(!present);
}

#[test]
fn a_private_owner_only_socket_is_reported_present() {
    let roots = roots_with_socket(Mode::PRIVATE_FILE);

    let present = block_on(private_socket_exists(&roots, SOCKET_PATH)).expect("a real private socket");

    assert!(present);
}

#[test]
fn a_socket_with_the_wrong_permissions_is_refused_rather_than_reported_present() {
    let roots = roots_with_socket(Mode::new(0o666));

    let error = block_on(private_socket_exists(&roots, SOCKET_PATH))
        .expect_err("world-writable is not trogonai's own private socket");

    assert!(matches!(error, PrivateSocketExistsError::WrongKind(_)));
}

#[test]
fn a_plain_file_where_the_socket_should_be_is_refused_rather_than_reported_present() {
    let run = MemoryPrivateDir::new();
    run.put_file("tmux.sock", &b"not a socket"[..], Mode::PRIVATE_FILE);
    let roots = MemoryPrivateRoots::new().with_root(SOCKET_PARENT, run);

    let error = block_on(private_socket_exists(&roots, SOCKET_PATH)).expect_err("a regular file is not a socket");

    assert!(matches!(error, PrivateSocketExistsError::WrongKind(_)));
}

#[test]
fn cleanup_if_unused_removes_a_private_socket_once_tmux_cannot_reach_it() {
    let roots = roots_with_socket(Mode::PRIVATE_FILE);
    let processes = Scripted::new(vec![Err(ProcessError::NotFound("tmux".to_owned()))]);

    block_on(cleanup_socket_if_unused(&processes, &roots, SOCKET_PATH));

    assert!(!block_on(private_socket_exists(&roots, SOCKET_PATH)).unwrap_or(true));
}

#[test]
fn cleanup_if_unused_leaves_a_socket_tmux_can_still_reach() {
    let roots = roots_with_socket(Mode::PRIVATE_FILE);
    let processes = Scripted::new(vec![Scripted::wrote("")]);

    block_on(cleanup_socket_if_unused(&processes, &roots, SOCKET_PATH));

    assert!(block_on(private_socket_exists(&roots, SOCKET_PATH)).unwrap_or(false));
}

#[test]
fn cleanup_checked_removes_the_socket_once_no_sessions_remain() {
    let roots = roots_with_socket(Mode::PRIVATE_FILE);
    let processes = Scripted::new(vec![Scripted::wrote("   \n")]);
    let listeners = FixedListening(Ok(false));

    block_on(cleanup_socket_if_unused_checked(
        &processes,
        &listeners,
        &roots,
        SOCKET_PATH,
    ))
    .expect("no sessions remain");

    assert!(!block_on(private_socket_exists(&roots, SOCKET_PATH)).unwrap_or(true));
}

#[test]
fn cleanup_checked_leaves_the_socket_while_a_session_remains() {
    let roots = roots_with_socket(Mode::PRIVATE_FILE);
    let processes = Scripted::new(vec![Scripted::wrote("0: 1 windows\n")]);
    let listeners = FixedListening(Ok(false));

    block_on(cleanup_socket_if_unused_checked(
        &processes,
        &listeners,
        &roots,
        SOCKET_PATH,
    ))
    .expect("a session remaining is not an error");

    assert!(block_on(private_socket_exists(&roots, SOCKET_PATH)).unwrap_or(false));
}

#[test]
fn cleanup_checked_removes_a_stale_socket_nothing_listens_on() {
    let roots = roots_with_socket(Mode::PRIVATE_FILE);
    let processes = Scripted::new(vec![Scripted::ended(ExitStatus::Code(1), "")]);
    let listeners = FixedListening(Ok(false));

    block_on(cleanup_socket_if_unused_checked(
        &processes,
        &listeners,
        &roots,
        SOCKET_PATH,
    ))
    .expect("a stale socket with no listener is removed");

    assert!(!block_on(private_socket_exists(&roots, SOCKET_PATH)).unwrap_or(true));
}

#[test]
fn cleanup_checked_reports_the_command_failure_when_something_still_listens() {
    let roots = roots_with_socket(Mode::PRIVATE_FILE);
    let processes = Scripted::new(vec![Scripted::ended(ExitStatus::Code(1), "")]);
    let listeners = FixedListening(Ok(true));

    let error = block_on(cleanup_socket_if_unused_checked(
        &processes,
        &listeners,
        &roots,
        SOCKET_PATH,
    ))
    .expect_err("a live listener means the command failure is not this socket's to explain");

    assert!(matches!(
        error,
        CleanupSocketIfUnusedError::Command(TmuxCommandError::Failed(_))
    ));
    assert!(block_on(private_socket_exists(&roots, SOCKET_PATH)).unwrap_or(false));
}

#[test]
fn cleanup_checked_does_nothing_when_the_socket_was_never_there() {
    let roots = empty_roots();
    let processes = Scripted::new(vec![]);
    let listeners = FixedListening(Ok(false));

    block_on(cleanup_socket_if_unused_checked(
        &processes,
        &listeners,
        &roots,
        SOCKET_PATH,
    ))
    .expect("nothing to clean up is not an error");
}

#[test]
fn a_session_is_reported_absent_when_no_socket_was_ever_created() {
    let roots = empty_roots();
    let processes = Scripted::new(vec![]);

    let present = block_on(owned_session_present(&processes, &roots, &paths(), IDENTITY)).expect("no socket at all");

    assert!(!present);
}

#[test]
fn a_session_under_trogonais_own_namespace_is_reported_present() {
    let roots = roots_with_socket(Mode::PRIVATE_FILE);
    let processes = Scripted::new(vec![
        Scripted::wrote(super::super::NAMESPACE_VALUE),
        Scripted::wrote(IDENTITY),
    ]);

    let present = block_on(owned_session_present(&processes, &roots, &paths(), IDENTITY))
        .expect("trogonai's own namespace and identity");

    assert!(present);
}

#[test]
fn a_session_under_a_foreign_namespace_is_reported_replaced() {
    let roots = roots_with_socket(Mode::PRIVATE_FILE);
    let processes = Scripted::new(vec![Scripted::wrote("someone-elses-namespace")]);

    let error =
        block_on(owned_session_present(&processes, &roots, &paths(), IDENTITY)).expect_err("a foreign namespace value");

    assert!(matches!(error, OwnedSessionPresentError::Replaced(_)));
}

#[test]
fn a_dead_socket_with_no_session_at_all_is_reported_absent_rather_than_failed() {
    let roots = roots_with_socket(Mode::PRIVATE_FILE);
    let processes = Scripted::new(vec![
        Scripted::ended(ExitStatus::Code(1), ""),
        Scripted::ended(ExitStatus::Code(1), ""),
    ]);

    let present = block_on(owned_session_present(&processes, &roots, &paths(), IDENTITY))
        .expect("no session at all downgrades a command failure to absence");

    assert!(!present);
}

#[test]
fn require_session_absent_is_satisfied_once_the_socket_is_gone() {
    let roots = empty_roots();
    let processes = Scripted::new(vec![]);

    block_on(require_session_absent(&processes, &roots, &paths())).expect("nothing left to be absent from");
}

#[test]
fn require_session_absent_fails_while_a_session_still_answers() {
    let roots = roots_with_socket(Mode::PRIVATE_FILE);
    let processes = Scripted::new(vec![Scripted::ended(ExitStatus::Code(0), "")]);

    let error = block_on(require_session_absent(&processes, &roots, &paths()))
        .expect_err("a session that still answers has not gone away");

    assert!(matches!(error, RequireSessionAbsentError::Incomplete(_)));
}

#[test]
fn waiting_for_absence_resolves_once_the_session_and_process_are_both_gone() {
    let roots = empty_roots();
    let processes = Scripted::new(vec![]);
    let background = Capturing(Err(BackgroundProcessError::ProcessNotFound));
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let seams = AbsenceSeams {
        processes: &processes,
        background_processes: &background,
        roots: &roots,
        clock: &clock,
        timer: &timer,
    };

    block_on(wait_for_owned_namespace_absent(
        &seams,
        &paths(),
        identity_evidence("4242", &token("linux:0123456789abcdef0123456789abcdef:1").to_string()),
    ))
    .expect("both the session and the process are already gone");
}

#[test]
fn waiting_for_absence_gives_up_once_the_settle_deadline_passes() {
    let roots = roots_with_socket(Mode::PRIVATE_FILE);
    let processes = Scripted::new(
        std::iter::repeat_with(|| Scripted::ended(ExitStatus::Code(0), ""))
            .take(256)
            .collect(),
    );
    let background = Capturing(Err(BackgroundProcessError::ProcessNotFound));
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let seams = AbsenceSeams {
        processes: &processes,
        background_processes: &background,
        roots: &roots,
        clock: &clock,
        timer: &timer,
    };

    let error = block_on(wait_for_owned_namespace_absent(
        &seams,
        &paths(),
        identity_evidence("4242", &token("linux:0123456789abcdef0123456789abcdef:1").to_string()),
    ))
    .expect_err("a session that never leaves eventually exceeds the settle deadline");

    assert!(matches!(
        error,
        RequireOwnedNamespaceAbsentError::Session(RequireSessionAbsentError::Incomplete(_))
    ));
}

#[test]
fn waiting_for_absence_fails_immediately_when_the_saved_process_is_still_running() {
    let roots = empty_roots();
    let processes = Scripted::new(vec![]);
    let saved_token = token("linux:0123456789abcdef0123456789abcdef:1");
    let background = Capturing(Ok(saved_token.clone()));
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let seams = AbsenceSeams {
        processes: &processes,
        background_processes: &background,
        roots: &roots,
        clock: &clock,
        timer: &timer,
    };

    let error = block_on(wait_for_owned_namespace_absent(
        &seams,
        &paths(),
        identity_evidence("4242", &saved_token.to_string()),
    ))
    .expect_err("a process that is still exactly the saved run has not gone away");

    assert!(matches!(
        error,
        RequireOwnedNamespaceAbsentError::Process(RequireSavedPaneProcessAbsentError::Incomplete(_))
    ));
}

#[test]
fn cleanup_with_evidence_removes_everything_once_the_session_kills_cleanly() {
    let files = MemoryFileSystem::new();
    let roots = roots_with_socket(Mode::PRIVATE_FILE);
    let processes = Scripted::new(vec![
        Scripted::wrote(super::super::NAMESPACE_VALUE),
        Scripted::wrote(IDENTITY),
        Scripted::wrote(&status_line("%1", "4242", true)),
        Scripted::wrote(""),
        Scripted::ended(ExitStatus::Code(1), ""),
        Scripted::ended(ExitStatus::Code(1), ""),
    ]);
    let background = Capturing(Err(BackgroundProcessError::ProcessNotFound));
    let listeners = FixedListening(Ok(false));
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let environment = NoEnvironment;
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Arc::new(Tracer::disabled().with_sink(sink.clone()));
    let bundle = NamespaceSeams {
        files: &files,
        processes: &processes,
        background_processes: &background,
        roots: &roots,
        listeners: &listeners,
        clock: &clock,
        timer: &timer,
        environment: &environment,
        tracer: &tracer,
    };

    block_on(cleanup_owned_namespace_with_evidence(
        &bundle,
        &paths(),
        IDENTITY,
        manifest_evidence(
            "%1",
            "4242",
            &token("linux:0123456789abcdef0123456789abcdef:1").to_string(),
        ),
    ))
    .expect("a clean kill leaves nothing to log");

    assert!(sink.lines().is_empty());
    assert!(!block_on(private_socket_exists(&roots, SOCKET_PATH)).unwrap_or(true));
}

#[test]
fn cleanup_with_evidence_stops_short_when_the_injection_variable_is_set() {
    let files = MemoryFileSystem::new();
    let roots = roots_with_socket(Mode::PRIVATE_FILE);
    let processes = Scripted::new(vec![
        Scripted::wrote(super::super::NAMESPACE_VALUE),
        Scripted::wrote(IDENTITY),
        Scripted::wrote(&status_line("%1", "4242", true)),
    ]);
    let background = Capturing(Err(BackgroundProcessError::ProcessNotFound));
    let listeners = FixedListening(Ok(false));
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let environment = MapEnvironment::new().with(FAIL_TMUX_CLOSE_CLEANUP_VAR, "1");
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Arc::new(Tracer::disabled().with_sink(sink.clone()));
    let bundle = NamespaceSeams {
        files: &files,
        processes: &processes,
        background_processes: &background,
        roots: &roots,
        listeners: &listeners,
        clock: &clock,
        timer: &timer,
        environment: &environment,
        tracer: &tracer,
    };

    let error = block_on(cleanup_owned_namespace_with_evidence(
        &bundle,
        &paths(),
        IDENTITY,
        manifest_evidence(
            "%1",
            "4242",
            &token("linux:0123456789abcdef0123456789abcdef:1").to_string(),
        ),
    ))
    .expect_err("the injection variable stops cleanup before the kill");

    assert!(matches!(error, CleanupOwnedNamespaceWithEvidenceError::Injected(_)));
    assert!(
        sink.lines().is_empty(),
        "the injected failure is not logged, unlike every other stage"
    );
}

#[test]
fn cleanup_with_evidence_logs_the_ownership_stage_by_name() {
    let files = MemoryFileSystem::new();
    let roots = roots_with_socket(Mode::PRIVATE_FILE);
    let processes = Scripted::new(vec![]);
    let background = Capturing(Err(BackgroundProcessError::ProcessNotFound));
    let listeners = FixedListening(Ok(false));
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let environment = NoEnvironment;
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Arc::new(Tracer::disabled().with_sink(sink.clone()));
    let bundle = NamespaceSeams {
        files: &files,
        processes: &processes,
        background_processes: &background,
        roots: &roots,
        listeners: &listeners,
        clock: &clock,
        timer: &timer,
        environment: &environment,
        tracer: &tracer,
    };

    block_on(cleanup_owned_namespace_with_evidence(
        &bundle,
        &paths(),
        IDENTITY,
        identity_evidence("4242", &token("linux:0123456789abcdef0123456789abcdef:1").to_string()),
    ))
    .expect_err("an unregistered root fails ownership, not absence");

    let lines = sink.lines();
    assert_eq!(1, lines.len());
    assert!(lines[0].contains("stage=ownership"));
}

#[test]
fn cleanup_checked_recovers_from_a_live_identity_when_no_manifest_was_ever_written() {
    let files = MemoryFileSystem::new();
    let roots = empty_roots();
    let processes = Scripted::new(vec![]);
    let background = Capturing(Err(BackgroundProcessError::ProcessNotFound));
    let listeners = FixedListening(Ok(false));
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let environment = NoEnvironment;
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Arc::new(Tracer::disabled().with_sink(sink.clone()));
    let bundle = NamespaceSeams {
        files: &files,
        processes: &processes,
        background_processes: &background,
        roots: &roots,
        listeners: &listeners,
        clock: &clock,
        timer: &timer,
        environment: &environment,
        tracer: &tracer,
    };

    block_on(cleanup_owned_namespace_checked(
        &bundle,
        "/var/lib/trogonai",
        "/run/trogonai",
        IDENTITY,
        Some(AuthenticatedProcessIdentity {
            pid: "4242".to_owned(),
            process_token: token("linux:0123456789abcdef0123456789abcdef:1").to_string(),
        }),
    ))
    .expect("no session and no manifest, but a live identity, is a clean no-op");
}

#[test]
fn cleanup_checked_fails_outright_with_neither_a_manifest_nor_a_live_identity() {
    let files = MemoryFileSystem::new();
    let roots = empty_roots();
    let processes = Scripted::new(vec![]);
    let background = Capturing(Err(BackgroundProcessError::ProcessNotFound));
    let listeners = FixedListening(Ok(false));
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let environment = NoEnvironment;
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Arc::new(Tracer::disabled().with_sink(sink.clone()));
    let bundle = NamespaceSeams {
        files: &files,
        processes: &processes,
        background_processes: &background,
        roots: &roots,
        listeners: &listeners,
        clock: &clock,
        timer: &timer,
        environment: &environment,
        tracer: &tracer,
    };

    let error = block_on(cleanup_owned_namespace_checked(
        &bundle,
        "/var/lib/trogonai",
        "/run/trogonai",
        IDENTITY,
        None,
    ))
    .expect_err("nothing at all names what to clean up");

    assert!(matches!(error, CleanupOwnedNamespaceCheckedError::Missing(_)));
}
