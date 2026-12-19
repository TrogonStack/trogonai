//! Unit tests.

use super::*;
use crate::{HostPolicy, NativeHostPolicy};
use trogonai_harness_host::background_process::BackgroundProcesses as _;
use trogonai_harness_types::process_token::TokenMatch;

#[test]
fn file_tool_components_are_in_the_shared_list() {
    for name in FILE_TOOL_COMPONENTS {
        assert!(
            constants::shared::TOOL_COMPONENTS.contains(&name),
            "{name} is not one of the shared file-tool components"
        );
    }
}

#[test]
fn command_capture_is_bounded_and_reports_original_size() {
    let mut capture = BoundedCapture::default();
    capture.take(&vec![b'x'; MAX_CAPTURE_BYTES - 1]);
    capture.take(b"yz");
    capture.take(&[b'w'; 5]);
    assert_eq!(capture.kept.len(), MAX_CAPTURE_BYTES);
    assert_eq!(capture.kept[MAX_CAPTURE_BYTES - 1], b'y');

    let captured = capture.into_captured();
    assert_eq!(captured.bytes.len(), MAX_CAPTURE_BYTES);
    assert_eq!(captured.total_bytes, MAX_CAPTURE_BYTES as u64 + 6);
    assert!(captured.truncated);

    let mut whole = BoundedCapture::default();
    whole.take(b"all of it");
    let captured = whole.into_captured();
    assert_eq!(captured.bytes, b"all of it");
    assert_eq!(captured.total_bytes, 9);
    assert!(!captured.truncated);
}

fn shell_workspace() -> ProcessWorkspace {
    ProcessWorkspace {
        pipelines: Arc::new(NativeProcessSpawn::new()),
        home: Some(PathBuf::from("/home/test")),
        cwd: std::env::temp_dir(),
    }
}

fn process_request(command: String, cancel: CancelToken, deadline: Option<Duration>) -> WorkspaceProcessRequest {
    WorkspaceProcessRequest {
        command,
        timeout: Duration::from_secs(30),
        deadline,
        cancel,
        max_result_bytes: 1024,
    }
}

fn running_pid(pid_file: &Path) -> bool {
    let Ok(pid) = std::fs::read_to_string(pid_file) else {
        return false;
    };
    std::process::Command::new("/bin/kill")
        .arg("-0")
        .arg(pid.trim())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Who currently holds `pid_file`'s process id, captured while it is known
/// to be running.
///
/// A bare `kill -0` cannot tell a process that is still running apart from
/// an unrelated process that was handed the same process id afterwards:
/// under enough churn, reaping a killed process and some other command
/// starting can land on the same number before a check gets around to
/// asking. Capturing the run's own identity here, rather than just its
/// process id, is what lets a later check tell "still this run" apart from
/// "a stranger wearing its number".
fn capture_identity(pid_file: &Path) -> trogonai_harness_types::process_token::ProcessInstanceToken {
    let pid = std::fs::read_to_string(pid_file)
        .expect("the process recorded its pid")
        .trim()
        .to_owned();
    trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
        trogonai_harness_host::Tracer::disabled(),
    )
    .capture_token(&pid)
    .expect("the process is alive when its identity is captured")
}

/// Whether `pid_file`'s process id still names the run `identity` was
/// captured from, rather than nothing or a since-arrived stranger.
fn still_the_same_process(
    pid_file: &Path,
    identity: &trogonai_harness_types::process_token::ProcessInstanceToken,
) -> bool {
    let Ok(pid) = std::fs::read_to_string(pid_file) else {
        return false;
    };
    matches!(
        trogonai_harness_host_native::background_process::NativeBackgroundProcesses::new(
            trogonai_harness_host::Tracer::disabled(),
        )
        .match_token(pid.trim(), identity),
        TokenMatch::Matched
    )
}

#[test]
fn a_command_that_writes_past_the_cap_is_bounded_while_it_runs() {
    let excess = 3 * MAX_CAPTURE_BYTES;
    let result = shell_workspace()
        .execute(format!("head -c {excess} /dev/zero; echo err >&2; exit 3"), 30_000)
        .expect("the command ran to its end");
    assert_eq!(result.exit_code, 3);
    assert_eq!(result.stdout.bytes.len(), MAX_CAPTURE_BYTES);
    assert_eq!(result.stdout.total_bytes, excess as u64);
    assert!(result.stdout.truncated);
    assert_eq!(result.stderr.bytes, b"err\n");
    assert!(!result.stderr.truncated);
}

#[test]
fn a_command_past_its_deadline_is_a_deadline_not_a_failure() {
    let started = std::time::Instant::now();
    let outcome = shell_workspace().execute("sleep 30".to_owned(), 100);
    assert!(matches!(outcome, Err(workspace::WorkspaceError::Deadline)));
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
}

#[test]
fn admitted_turn_deadline_reaps_the_process_after_partial_side_effects() {
    let root = std::env::temp_dir().join(format!(
        "trogonai-workspace-deadline-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("deadline fixture root");
    let partial = root.join("partial");
    let pid = root.join("pid");
    let command = format!(
        "echo $$ > '{}'; printf partial > '{}'; sleep 30",
        pid.display(),
        partial.display()
    );
    let started = std::time::Instant::now();

    let (identity_tx, identity_rx) = std::sync::mpsc::channel();
    let ready = partial.clone();
    let pid_file = pid.clone();
    let watcher = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !ready.exists() {
            assert!(std::time::Instant::now() < deadline, "process did not start");
            std::thread::yield_now();
        }
        let _ = identity_tx.send(capture_identity(&pid_file));
    });

    let outcome = futures_executor::block_on(shell_workspace().execute_admitted(process_request(
        command,
        CancelToken::new(),
        Some(Duration::from_secs(1)),
    )));
    watcher.join().expect("the identity watcher completed");
    let identity = identity_rx
        .recv()
        .expect("the process identity was captured while it ran");

    assert!(matches!(outcome, Err(workspace::WorkspaceError::Deadline)));
    assert_eq!(
        std::fs::read_to_string(partial).expect("partial side effect"),
        "partial"
    );
    assert!(!still_the_same_process(&pid, &identity));
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn admitted_cancellation_reaps_the_process_after_partial_side_effects() {
    let root = std::env::temp_dir().join(format!(
        "trogonai-workspace-cancel-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("cancellation fixture root");
    let partial = root.join("partial");
    let pid = root.join("pid");
    let command = format!(
        "echo $$ > '{}'; printf partial > '{}'; sleep 30",
        pid.display(),
        partial.display()
    );
    let cancel = CancelToken::new();
    let stop = cancel.clone();
    let ready = partial.clone();
    let canceller = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !ready.exists() {
            assert!(std::time::Instant::now() < deadline, "process did not start");
            std::thread::yield_now();
        }
        stop.cancel();
    });

    let outcome =
        futures_executor::block_on(shell_workspace().execute_admitted(process_request(command, cancel, None)));
    canceller.join().expect("canceller");

    assert!(matches!(outcome, Err(workspace::WorkspaceError::Cancelled)));
    assert_eq!(
        std::fs::read_to_string(partial).expect("partial side effect"),
        "partial"
    );
    assert!(!running_pid(&pid));
}

#[test]
fn a_cancelled_run_is_reported_as_cancelled() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let pipeline = Pipeline::of(vec![Command::new("/bin/sh").arg("-c").arg("sleep 30")]).stopped_by(cancel);
    let outcome = futures_executor::block_on(run_bounded(&NativeProcessSpawn::new(), pipeline));
    assert!(matches!(outcome, Err(ProcessError::Cancelled)), "{outcome:?}");
}

#[test]
fn dangerous_capabilities_stay_absent_by_default() {
    let policy = NativeHostPolicy::new(native_capabilities(
        NativeBootstrapOptions::default(),
        PathBuf::from("/home/test"),
        PathBuf::from("/work"),
    ));
    let info = policy.workspace_info().expect("policy").expect("workspace");
    assert_eq!(info.root, "/work");
    assert!(matches!(
        policy.execute("pwd".to_owned(), 100),
        Err(workspace::WorkspaceError::Denied)
    ));
    assert!(policy.list_tools().expect("tools").is_empty());
    assert_eq!(
        policy.open_url("https://example.com".to_owned()),
        url_opener::OpenOutcome::Denied
    );
}
