use trogonai_harness_tooling::command_contract::CommandStatus;
use trogonai_harness_tooling::managed_execution::{Snapshot, SnapshotState};
use trogonai_harness_tooling::managed_execution_contract::{Backend, Persistence};

use super::super::format_snapshot;
use super::*;

fn snapshot(state: SnapshotState, output: &str) -> Snapshot {
    Snapshot {
        execution_id: "shell-7".to_owned(),
        command: "cat stable.txt".to_owned(),
        cwd: "/w".to_owned(),
        retained: matches!(state, SnapshotState::Running),
        state,
        backend: Backend::Captured,
        persistence: Persistence::Process,
        output_delta: output.as_bytes().to_vec(),
        output_truncated: false,
        output_incomplete: false,
        duration_ms: None,
        output_file: None,
        output_framed_bytes: 0,
        stdout_bytes: output.len(),
        stderr_bytes: 0,
        error_name: None,
    }
}

fn evidence(snapshot: &Snapshot) -> ShellEvidence {
    ShellEvidence::parse(&format_snapshot(snapshot, None).unwrap()).unwrap()
}

#[test]
fn duration_and_spool_names_do_not_change_what_a_run_established() {
    let mut first = snapshot(SnapshotState::Completed(CommandStatus::ExitCode(0)), "stable\n");
    first.duration_ms = Some(3);
    first.output_file = Some("command-replay-0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f.bin".into());
    let mut second = first.clone();
    second.duration_ms = Some(41);
    second.output_file = Some("command-replay-a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.bin".into());
    assert_ne!(
        format_snapshot(&first, None).unwrap(),
        format_snapshot(&second, None).unwrap()
    );
    assert_eq!(evidence(&first).content(), evidence(&second).content());
}

#[test]
fn changed_output_exit_status_and_state_are_new_content() {
    let completed = evidence(&snapshot(
        SnapshotState::Completed(CommandStatus::ExitCode(0)),
        "stable\n",
    ));
    let other_output = evidence(&snapshot(
        SnapshotState::Completed(CommandStatus::ExitCode(0)),
        "changed\n",
    ));
    let other_status = evidence(&snapshot(
        SnapshotState::Completed(CommandStatus::ExitCode(1)),
        "stable\n",
    ));
    let running = evidence(&snapshot(SnapshotState::Running, "stable\n"));
    assert_ne!(completed.content(), other_output.content());
    assert_ne!(completed.content(), other_status.content());
    assert_ne!(completed.content(), running.content());
}

#[test]
fn content_addressed_replay_handles_are_kept_by_digest() {
    let handle = |content: &[u8]| {
        ArtifactHandle::new(
            format!("capture{}", trogonai_harness_tooling::command_replay::SPOOL_SUFFIX),
            trogonai_harness_tooling::command_replay::SPOOL_SUFFIX,
        )
        .unwrap()
        .content_addressed(&ContentHash::of(content))
        .to_string()
    };
    let mut first = snapshot(SnapshotState::Completed(CommandStatus::ExitCode(0)), "head");
    first.output_file = Some(handle(b"first"));
    let mut second = first.clone();
    second.output_file = Some(handle(b"other"));
    assert_ne!(evidence(&first).content(), evidence(&second).content());
}

#[test]
fn a_running_observation_names_the_session_it_can_be_observed_through() {
    let running = evidence(&snapshot(SnapshotState::Running, ""));
    assert!(running.is_running());
    assert_eq!(running.session().map(ShellSessionId::as_str), Some("shell-7"));
    let completed = evidence(&snapshot(SnapshotState::Completed(CommandStatus::ExitCode(0)), ""));
    assert!(!completed.is_running());
    assert_eq!(completed.session(), None);
}

#[test]
fn plain_text_is_not_a_shell_observation() {
    assert_eq!(ShellEvidence::parse("shell result is unavailable"), None);
    assert_eq!(ShellEvidence::parse(r#"{"state":"running"}"#), None);
}
