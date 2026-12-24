use std::collections::VecDeque;
use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::background_process::BackgroundProcessError;

use super::super::manifest::{AuthenticatedProcessIdentity, ManifestWire};
use super::*;

const IDENTITY: &str = "0123456789abcdef0123456789abcdef";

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

#[test]
fn probe_confirms_a_supported_tmux_version() {
    let processes = Scripted::new(vec![Scripted::wrote("tmux 3.2\n")]);
    assert!(block_on(probe(&processes)).is_ok());
}

#[test]
fn probe_reports_unavailable_when_tmux_is_not_found() {
    let processes = Scripted::new(vec![Err(ProcessError::NotFound("tmux".to_owned()))]);
    assert!(matches!(
        block_on(probe(&processes)),
        Err(TmuxProbeError::Unavailable(_))
    ));
}

#[test]
fn probe_reports_incompatible_for_a_too_old_version() {
    let processes = Scripted::new(vec![Scripted::wrote("tmux 3.1\n")]);
    assert!(matches!(
        block_on(probe(&processes)),
        Err(TmuxProbeError::Incompatible(_))
    ));
}

#[test]
fn probe_reports_incompatible_when_the_version_does_not_parse() {
    let processes = Scripted::new(vec![Scripted::wrote("not a version\n")]);
    assert!(matches!(
        block_on(probe(&processes)),
        Err(TmuxProbeError::Incompatible(_))
    ));
}

#[test]
fn run_tmux_returns_stdout_on_success() {
    let processes = Scripted::new(vec![Scripted::wrote("hello\n")]);
    let stdout = block_on(run_tmux(&processes, "/tmp/tmux.sock", &["list-sessions"])).expect("a successful run");
    assert_eq!(b"hello\n".as_slice(), stdout.as_slice());
}

#[test]
fn run_tmux_reports_unavailable_when_tmux_is_not_found() {
    let processes = Scripted::new(vec![Err(ProcessError::NotFound("tmux".to_owned()))]);
    assert!(matches!(
        block_on(run_tmux(&processes, "/tmp/tmux.sock", &["list-sessions"])),
        Err(TmuxCommandError::Unavailable(_))
    ));
}

#[test]
fn run_tmux_reports_failed_on_a_nonzero_exit() {
    let processes = Scripted::new(vec![Scripted::ended(ExitStatus::Code(1), "")]);
    assert!(matches!(
        block_on(run_tmux(&processes, "/tmp/tmux.sock", &["list-sessions"])),
        Err(TmuxCommandError::Failed(_))
    ));
}

#[test]
fn run_tmux_no_output_discards_stdout_on_success() {
    let processes = Scripted::new(vec![Scripted::wrote("discarded\n")]);
    assert!(block_on(run_tmux_no_output(&processes, "/tmp/tmux.sock", &["kill-server"])).is_ok());
}

#[test]
fn kill_session_at_swallows_a_failure() {
    let processes = Scripted::new(vec![Err(ProcessError::NotFound("tmux".to_owned()))]);
    block_on(kill_session_at(&processes, "/tmp/tmux.sock", "trogonai-session"));
}

#[test]
fn ensure_namespace_allows_an_unset_namespace_option() {
    let processes = Scripted::new(vec![Scripted::ended(ExitStatus::Code(1), "")]);
    assert!(block_on(ensure_namespace(&processes, &paths())).is_ok());
}

#[test]
fn ensure_namespace_allows_the_option_already_set_to_trogonai_value() {
    let processes = Scripted::new(vec![Scripted::wrote("1\n")]);
    assert!(block_on(ensure_namespace(&processes, &paths())).is_ok());
}

#[test]
fn ensure_namespace_rejects_a_foreign_namespace_value() {
    let processes = Scripted::new(vec![Scripted::wrote("someone-elses-namespace\n")]);
    assert!(matches!(
        block_on(ensure_namespace(&processes, &paths())),
        Err(EnsureNamespaceError::Foreign(_))
    ));
}

#[test]
fn validate_namespace_confirms_a_matching_identity() {
    let processes = Scripted::new(vec![Scripted::wrote("1\n"), Scripted::wrote("backend-a\n")]);
    assert!(block_on(validate_namespace(&processes, &paths(), "backend-a")).is_ok());
}

#[test]
fn validate_namespace_rejects_a_foreign_namespace() {
    let processes = Scripted::new(vec![Scripted::wrote("someone-elses-namespace\n")]);
    assert!(matches!(
        block_on(validate_namespace(&processes, &paths(), "backend-a")),
        Err(ValidateNamespaceError::Foreign(_))
    ));
}

#[test]
fn validate_namespace_rejects_a_mismatched_identity() {
    let processes = Scripted::new(vec![Scripted::wrote("1\n"), Scripted::wrote("backend-b\n")]);
    assert!(matches!(
        block_on(validate_namespace(&processes, &paths(), "backend-a")),
        Err(ValidateNamespaceError::IdentityMismatch(_))
    ));
}

#[test]
fn session_exists_is_true_on_exit_zero() {
    let processes = Scripted::new(vec![Scripted::ended(ExitStatus::Code(0), "")]);
    assert_eq!(Ok(true), block_on(session_exists(&processes, &paths())).map_err(|_| ()));
}

#[test]
fn session_exists_is_false_on_exit_one() {
    let processes = Scripted::new(vec![Scripted::ended(ExitStatus::Code(1), "")]);
    assert_eq!(
        Ok(false),
        block_on(session_exists(&processes, &paths())).map_err(|_| ())
    );
}

#[test]
fn session_exists_fails_on_any_other_exit() {
    let processes = Scripted::new(vec![Scripted::ended(ExitStatus::Code(2), "")]);
    assert!(matches!(
        block_on(session_exists(&processes, &paths())),
        Err(SessionExistsError::Failed(_))
    ));
}

#[test]
fn inspect_pane_parses_a_well_formed_reply() {
    let processes = Scripted::new(vec![Scripted::wrote(&status_line("%1", "4242", false))]);
    let pane = block_on(inspect_pane(&processes, &paths())).expect("a well-formed pane");
    assert_eq!("%1", pane.pane_id);
    assert_eq!("4242", pane.pane_pid);
}

#[test]
fn inspect_pane_reports_malformed_on_bad_utf8() {
    let processes = Scripted::new(vec![Ok(ProcessOutput {
        completeness: trogonai_harness_host::OutputCompleteness::Complete,
        status: ExitStatus::Code(0),
        stdout: vec![0xFF, 0xFE],
        stderr: Vec::new(),
    })]);
    assert!(matches!(
        block_on(inspect_pane(&processes, &paths())),
        Err(InspectPaneError::Malformed(_))
    ));
}

#[test]
fn validate_owned_pane_reports_present_and_alive_on_a_matching_token() {
    let processes = Scripted::new(vec![Scripted::wrote(&status_line("%1", "4242", false))]);
    let background = Capturing(Ok(token("linux:0123456789abcdef0123456789abcdef:1")));
    let evidence = manifest_evidence("%1", "4242", "linux:0123456789abcdef0123456789abcdef:1");
    let state = block_on(validate_owned_pane(&processes, &background, &paths(), evidence)).expect("an owned pane");
    assert!(matches!(state, OwnedPaneState::Present(false)));
}

#[test]
fn validate_owned_pane_skips_the_token_check_when_the_pane_is_already_dead() {
    let processes = Scripted::new(vec![Scripted::wrote(&status_line("%1", "4242", true))]);
    let background = Capturing(Err(BackgroundProcessError::Unsupported));
    let evidence = manifest_evidence("%1", "4242", "linux:0123456789abcdef0123456789abcdef:1");
    let state = block_on(validate_owned_pane(&processes, &background, &paths(), evidence))
        .expect("a dead pane needs no token check");
    assert!(matches!(state, OwnedPaneState::Present(true)));
}

#[test]
fn validate_owned_pane_reports_missing_when_the_session_is_gone() {
    let processes = Scripted::new(vec![
        Scripted::ended(ExitStatus::Code(1), ""),
        Scripted::ended(ExitStatus::Code(1), ""),
    ]);
    let background = Capturing(Err(BackgroundProcessError::Unsupported));
    let evidence = identity_evidence("4242", "linux:0123456789abcdef0123456789abcdef:1");
    let state = block_on(validate_owned_pane(&processes, &background, &paths(), evidence)).expect("a missing session");
    assert!(matches!(state, OwnedPaneState::Missing));
}

#[test]
fn validate_owned_pane_reports_replaced_when_the_session_exists_but_the_pane_does_not() {
    let processes = Scripted::new(vec![
        Scripted::ended(ExitStatus::Code(1), ""),
        Scripted::ended(ExitStatus::Code(0), ""),
    ]);
    let background = Capturing(Err(BackgroundProcessError::Unsupported));
    let evidence = identity_evidence("4242", "linux:0123456789abcdef0123456789abcdef:1");
    assert!(matches!(
        block_on(validate_owned_pane(&processes, &background, &paths(), evidence)),
        Err(ValidateOwnedPaneError::Replaced(_))
    ));
}

#[test]
fn validate_owned_pane_reports_replaced_on_a_pane_id_mismatch() {
    let processes = Scripted::new(vec![Scripted::wrote(&status_line("%2", "4242", false))]);
    let background = Capturing(Ok(token("linux:0123456789abcdef0123456789abcdef:1")));
    let evidence = manifest_evidence("%1", "4242", "linux:0123456789abcdef0123456789abcdef:1");
    assert!(matches!(
        block_on(validate_owned_pane(&processes, &background, &paths(), evidence)),
        Err(ValidateOwnedPaneError::Replaced(_))
    ));
}

#[test]
fn validate_owned_pane_reports_replaced_on_a_pid_mismatch() {
    let processes = Scripted::new(vec![Scripted::wrote(&status_line("%1", "9999", false))]);
    let background = Capturing(Ok(token("linux:0123456789abcdef0123456789abcdef:1")));
    let evidence = manifest_evidence("%1", "4242", "linux:0123456789abcdef0123456789abcdef:1");
    assert!(matches!(
        block_on(validate_owned_pane(&processes, &background, &paths(), evidence)),
        Err(ValidateOwnedPaneError::Replaced(_))
    ));
}

#[test]
fn validate_owned_pane_reports_replaced_when_the_saved_token_does_not_parse() {
    let processes = Scripted::new(vec![Scripted::wrote(&status_line("%1", "4242", false))]);
    let background = Capturing(Ok(token("linux:0123456789abcdef0123456789abcdef:1")));
    let evidence = manifest_evidence("%1", "4242", "not-a-token");
    assert!(matches!(
        block_on(validate_owned_pane(&processes, &background, &paths(), evidence)),
        Err(ValidateOwnedPaneError::Replaced(_))
    ));
}

#[test]
fn validate_owned_pane_reports_replaced_on_a_mismatched_token() {
    let processes = Scripted::new(vec![Scripted::wrote(&status_line("%1", "4242", false))]);
    let background = Capturing(Ok(token("linux:0123456789abcdef0123456789abcdef:9")));
    let evidence = manifest_evidence("%1", "4242", "linux:0123456789abcdef0123456789abcdef:1");
    assert!(matches!(
        block_on(validate_owned_pane(&processes, &background, &paths(), evidence)),
        Err(ValidateOwnedPaneError::Replaced(_))
    ));
}

#[test]
fn validate_owned_pane_reports_identity_unavailable_when_the_host_cannot_say() {
    let processes = Scripted::new(vec![Scripted::wrote(&status_line("%1", "4242", false))]);
    let background = Capturing(Err(BackgroundProcessError::Unsupported));
    let evidence = manifest_evidence("%1", "4242", "linux:0123456789abcdef0123456789abcdef:1");
    assert!(matches!(
        block_on(validate_owned_pane(&processes, &background, &paths(), evidence)),
        Err(ValidateOwnedPaneError::IdentityUnavailable(_))
    ));
}

#[test]
fn require_saved_pane_process_absent_is_ok_when_the_process_is_gone() {
    let background = Capturing(Err(BackgroundProcessError::ProcessNotFound));
    let evidence = identity_evidence("4242", "linux:0123456789abcdef0123456789abcdef:1");
    assert!(require_saved_pane_process_absent(&background, evidence).is_ok());
}

#[test]
fn require_saved_pane_process_absent_is_ok_when_the_pid_was_reused() {
    let background = Capturing(Ok(token("linux:0123456789abcdef0123456789abcdef:9")));
    let evidence = identity_evidence("4242", "linux:0123456789abcdef0123456789abcdef:1");
    assert!(require_saved_pane_process_absent(&background, evidence).is_ok());
}

#[test]
fn require_saved_pane_process_absent_reports_incomplete_when_still_running() {
    let background = Capturing(Ok(token("linux:0123456789abcdef0123456789abcdef:1")));
    let evidence = identity_evidence("4242", "linux:0123456789abcdef0123456789abcdef:1");
    assert!(matches!(
        require_saved_pane_process_absent(&background, evidence),
        Err(RequireSavedPaneProcessAbsentError::Incomplete(_))
    ));
}

#[test]
fn require_saved_pane_process_absent_reports_identity_unavailable() {
    let background = Capturing(Err(BackgroundProcessError::Unsupported));
    let evidence = identity_evidence("4242", "linux:0123456789abcdef0123456789abcdef:1");
    assert!(matches!(
        require_saved_pane_process_absent(&background, evidence),
        Err(RequireSavedPaneProcessAbsentError::IdentityUnavailable(_))
    ));
}

#[test]
fn require_saved_pane_process_absent_reports_replaced_when_the_saved_token_does_not_parse() {
    let background = Capturing(Ok(token("linux:0123456789abcdef0123456789abcdef:1")));
    let evidence = identity_evidence("4242", "not-a-token");
    assert!(matches!(
        require_saved_pane_process_absent(&background, evidence),
        Err(RequireSavedPaneProcessAbsentError::Replaced(_))
    ));
}
