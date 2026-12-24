use super::*;

use std::num::NonZeroUsize;

use trogonai_harness_types::{
    CommittedFileContent, CommittedFileKind, CommittedFilePresentation, DiffStat, ReadCoverage, ToolCallId, ToolName,
    ToolResultObservations,
};

fn call(name: &str, arguments: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("call").unwrap(),
        ToolName::new(name).unwrap(),
        arguments.to_owned(),
    )
}

fn committed(content: CommittedFileContent) -> ToolResultMemory {
    let mut presentation = CommittedFilePresentation::new(
        "artifact.txt",
        CommittedFileKind::Edited,
        Vec::new(),
        DiffStat {
            additions: 1,
            deletions: 1,
        },
    );
    presentation.after_content = Some(content);
    ToolResultMemory::inline(0, 0, false).committing(presentation)
}

fn fingerprint(memory: &ToolResultMemory) -> EvidenceFingerprint {
    EvidenceFingerprint::of(
        &call("write_file", r#"{"path":"artifact.txt"}"#),
        false,
        "committed",
        Some(memory),
    )
}

#[test]
fn new_artifact_handles_do_not_turn_identical_committed_content_into_new_evidence() {
    let digest = ContentHash::of(b"saved content");
    let first = committed(CommittedFileContent::spilled("first-artifact", 13, digest, "saved"));
    let second = committed(CommittedFileContent::spilled("second-artifact", 13, digest, "saved"));
    assert_eq!(fingerprint(&first), fingerprint(&second));
}

#[test]
fn a_changed_spilled_content_digest_is_new_evidence() {
    let first = committed(CommittedFileContent::spilled(
        "artifact",
        13,
        ContentHash::of(b"first content"),
        "saved",
    ));
    let second = committed(CommittedFileContent::spilled(
        "artifact",
        13,
        ContentHash::of(b"other content"),
        "saved",
    ));
    assert_ne!(fingerprint(&first), fingerprint(&second));
}

#[test]
fn inline_and_spilled_snapshots_of_the_same_content_have_the_same_identity() {
    let content = "saved content";
    let inline = committed(CommittedFileContent::inline(content));
    let spilled = committed(CommittedFileContent::spilled(
        "artifact",
        content.len(),
        ContentHash::of(content.as_bytes()),
        "saved",
    ));
    assert_eq!(fingerprint(&inline), fingerprint(&spilled));
}

#[test]
fn changed_typed_observation_coverage_is_new_evidence() {
    let first = ToolResultMemory::inline(0, 0, false).observing(ToolResultObservations {
        coverage: Some(ReadCoverage::FileShown),
        ..Default::default()
    });
    let second = ToolResultMemory::inline(0, 0, false).observing(ToolResultObservations {
        coverage: Some(ReadCoverage::FileHashed),
        ..Default::default()
    });
    assert_ne!(fingerprint(&first), fingerprint(&second));
}

#[test]
fn recursively_reordered_json_objects_have_the_same_evidence_identity() {
    let read = call("read_file", r#"{"path":"a"}"#);
    let first = r#"{"a":1,"nested":{"c":3,"b":2},"array":[{"e":5,"d":4}]}"#;
    let second = r#"{"array":[{"d":4,"e":5}],"nested":{"b":2,"c":3},"a":1}"#;
    assert_eq!(
        EvidenceFingerprint::of(&read, false, first, None),
        EvidenceFingerprint::of(&read, false, second, None),
    );
}

#[test]
fn reordered_json_arrays_remain_different_evidence() {
    let read = call("read_file", r#"{"path":"a"}"#);
    assert_ne!(
        EvidenceFingerprint::of(&read, false, "[1,2]", None),
        EvidenceFingerprint::of(&read, false, "[2,1]", None),
    );
}

fn replay(stem: &str, content: &[u8]) -> ToolResultMemory {
    let handle = trogonai_harness_types::ArtifactHandle::new(
        format!("{stem}{}", trogonai_harness_tooling::command_replay::SPOOL_SUFFIX),
        trogonai_harness_tooling::command_replay::SPOOL_SUFFIX,
    )
    .unwrap()
    .content_addressed(&ContentHash::of(content));
    ToolResultMemory::inline(0, 0, false).replayable(trogonai_harness_types::CommandOutputReplay::Available(
        trogonai_harness_types::CommandOutputReplayDescriptor {
            handle: handle.to_string(),
            framed_bytes: content.len(),
        },
    ))
}

#[test]
fn changed_same_size_retained_replay_digest_is_new_evidence() {
    assert_ne!(
        fingerprint(&replay("capture", b"first")),
        fingerprint(&replay("capture", b"other")),
    );
}

#[test]
fn incidental_replay_handle_stems_are_not_new_evidence() {
    assert_eq!(
        fingerprint(&replay("first-capture", b"saved")),
        fingerprint(&replay("second-capture", b"saved")),
    );
}

#[test]
fn the_same_output_from_different_arguments_is_new_evidence() {
    assert_ne!(
        EvidenceFingerprint::of(&call("probe", r#"{"target":"a"}"#), false, "ok", None),
        EvidenceFingerprint::of(&call("probe", r#"{"target":"b"}"#), false, "ok", None),
    );
}

#[test]
fn the_same_output_from_a_different_tool_is_new_evidence() {
    assert_ne!(
        EvidenceFingerprint::of(&call("probe", "{}"), false, "ok", None),
        EvidenceFingerprint::of(&call("ping", "{}"), false, "ok", None),
    );
}

#[test]
fn reordered_argument_keys_are_the_same_call() {
    assert_eq!(
        EvidenceFingerprint::of(&call("probe", r#"{"a":1,"b":2}"#), false, "ok", None),
        EvidenceFingerprint::of(&call("probe", r#"{"b":2,"a":1}"#), false, "ok", None),
    );
}

fn tiny_progress(entries: usize, rounds: usize) -> ToolProgress {
    ToolProgress::new(
        ToolProgressPolicy::DEFAULT
            .with_evidence_capacity(ProgressEvidenceCapacity::new(NonZeroUsize::new(entries).unwrap()))
            .with_stall_limit(StalledRoundLimit::new(NonZeroUsize::new(rounds).unwrap())),
    )
}

fn step(progress: &mut ToolProgress) -> Option<ProgressEnding> {
    progress.finish_step(&trogonai_harness_host::memory::FixedClock::new());
    progress.ending()
}

#[test]
fn a_stalling_loop_is_warned_once_halfway_to_its_limit() {
    let mut progress = tiny_progress(4, 8);
    progress.observe(settled(0));
    assert_eq!(step(&mut progress), None);
    for round in 1..=8 {
        progress.observe(settled(0));
        let ending = step(&mut progress);
        assert_eq!(ending.is_some(), round == 8, "round {round}");
        let warning = progress.take_warning();
        assert_eq!(warning.is_some(), round == 4, "round {round}");
        if let Some(warning) = warning {
            assert_eq!(warning.to_string(), "stalled_rounds=4 remaining_rounds=4");
        }
    }
}

#[test]
fn new_evidence_and_steering_each_earn_a_stalling_loop_another_warning() {
    let mut progress = tiny_progress(4, 4);
    let stall = |progress: &mut ToolProgress| {
        for _ in 0..2 {
            progress.observe(settled(0));
            assert_eq!(step(progress), None);
        }
        progress.take_warning()
    };
    progress.observe(settled(0));
    assert_eq!(step(&mut progress), None);
    assert!(stall(&mut progress).is_some());
    progress.observe(settled(1));
    assert_eq!(step(&mut progress), None);
    assert_eq!(progress.take_warning(), None);
    assert!(stall(&mut progress).is_some());
    progress.accept_steering();
    assert_eq!(progress.take_warning(), None);
    assert!(stall(&mut progress).is_some());
}

#[test]
fn an_allowance_of_one_round_leaves_no_room_for_a_warning() {
    let mut progress = tiny_progress(4, 1);
    progress.observe(settled(0));
    assert_eq!(step(&mut progress), None);
    progress.observe(settled(0));
    assert!(step(&mut progress).is_some());
    assert_eq!(progress.take_warning(), None);
}

#[test]
fn waiting_on_a_running_operation_is_not_warned_about() {
    let mut progress = waiting_progress(std::time::Duration::from_secs(600));
    progress.observe(settled(0));
    assert_eq!(step(&mut progress), None);
    for _ in 0..20 {
        progress.observe(ToolObservation::Pending {
            evidence: evidence(0),
            operation: LiveOperation::Shell(None),
        });
        assert_eq!(step(&mut progress), None);
        assert_eq!(progress.take_warning(), None);
    }
}

fn settled(round: usize) -> ToolObservation {
    ToolObservation::Settled(evidence(round))
}

fn evidence(round: usize) -> EvidenceFingerprint {
    EvidenceFingerprint::of(&call("probe", "{}"), false, &format!("round {round}"), None)
}

#[test]
fn a_full_evidence_budget_keeps_counting_new_evidence_as_progress() {
    let mut progress = tiny_progress(1, 2);
    for round in 0..32 {
        progress.observe(settled(round));
        assert_eq!(step(&mut progress), None, "round {round}");
    }
}

#[test]
fn a_full_evidence_budget_still_recognises_the_evidence_it_keeps_seeing() {
    let mut progress = tiny_progress(1, 2);
    progress.observe(settled(0));
    assert_eq!(step(&mut progress), None);
    progress.observe(settled(1));
    assert_eq!(step(&mut progress), None);
    progress.observe(settled(1));
    assert_eq!(step(&mut progress), None);
    progress.observe(settled(1));
    assert_eq!(step(&mut progress), Some(ProgressEnding::NoNewObservableEvidence));
}

#[test]
fn recently_repeated_evidence_outlives_older_entries_when_the_budget_is_full() {
    let mut progress = tiny_progress(2, 1);
    progress.observe(settled(0));
    progress.observe(settled(1));
    progress.observe(settled(0));
    progress.observe(settled(2));
    assert_eq!(step(&mut progress), None);
    progress.observe(settled(0));
    assert_eq!(step(&mut progress), Some(ProgressEnding::NoNewObservableEvidence));
}

#[test]
fn steering_gives_a_stalling_loop_a_fresh_allowance() {
    let mut progress = tiny_progress(4, 2);
    progress.observe(settled(0));
    assert_eq!(step(&mut progress), None);
    progress.observe(settled(0));
    assert_eq!(step(&mut progress), None);
    progress.accept_steering();
    progress.observe(settled(0));
    assert_eq!(step(&mut progress), None);
    progress.observe(settled(0));
    assert_eq!(step(&mut progress), Some(ProgressEnding::NoNewObservableEvidence));
}

#[test]
fn a_repeated_batch_larger_than_the_evidence_budget_stops() {
    let mut progress = tiny_progress(4, 2);
    let mut endings = Vec::new();
    for _ in 0..4 {
        for file in 0..5 {
            progress.observe(settled(file));
        }
        endings.push(step(&mut progress));
    }
    assert_eq!(
        endings,
        [
            None,
            None,
            Some(ProgressEnding::NoNewObservableEvidence),
            Some(ProgressEnding::NoNewObservableEvidence)
        ]
    );
}

#[test]
fn new_batches_larger_than_the_evidence_budget_are_progress() {
    let mut progress = tiny_progress(4, 2);
    for round in 0..16 {
        for file in 0..5 {
            progress.observe(settled(round * 5 + file));
        }
        assert_eq!(step(&mut progress), None, "round {round}");
    }
}

fn shell_output(state: &str, session: Option<&str>, duration_ms: u64, handle: &str) -> String {
    serde_json::json!({
        "session_id": session,
        "state": state,
        "backend": "captured",
        "persistence": "process",
        "output_truncated": false,
        "output_incomplete": false,
        "output_terminal_safe": true,
        "full_output_handle": handle,
        "exit_code": (state == "completed").then_some(0),
        "signal": null,
        "termination_indeterminate": false,
        "duration_ms": (state == "completed").then_some(duration_ms),
        "accepted_bytes": null,
        "error": null,
        "retry_guidance": null,
        "output_delta": if state == "completed" { "stable\n" } else { "" },
    })
    .to_string()
}

#[test]
fn a_repeated_shell_command_is_the_same_evidence_however_long_it_took() {
    let run = call("shell", r#"{"action":"run","command":"cat stable.txt"}"#);
    let first = shell_output(
        "completed",
        None,
        3,
        "command-replay-0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f.bin",
    );
    let second = shell_output(
        "completed",
        None,
        41,
        "command-replay-a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1.bin",
    );
    assert_eq!(
        ToolObservation::of(&run, false, &first, None),
        ToolObservation::of(&run, false, &second, None),
    );
    assert!(matches!(
        ToolObservation::of(&run, false, &first, None),
        ToolObservation::Settled(_)
    ));
}

#[test]
fn shell_bookkeeping_only_counts_for_the_shell_tool() {
    let probe = call("probe", "{}");
    assert_ne!(
        EvidenceFingerprint::of(&probe, false, &shell_output("completed", None, 3, "a.bin"), None),
        EvidenceFingerprint::of(&probe, false, &shell_output("completed", None, 4, "a.bin"), None),
    );
}

fn poll() -> ToolObservation {
    ToolObservation::of(
        &call(
            "shell",
            r#"{"action":"interact","session_id":"shell-r","chars":"","yield_time_ms":5000}"#,
        ),
        false,
        &shell_output(
            "running",
            Some("shell-r"),
            0,
            "command-replay-0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f.bin",
        ),
        None,
    )
}

fn waiting_progress(limit: std::time::Duration) -> ToolProgress {
    ToolProgress::new(
        ToolProgressPolicy::DEFAULT
            .with_stall_limit(StalledRoundLimit::new(NonZeroUsize::new(2).unwrap()))
            .with_live_wait_limit(LiveWaitLimit::new(limit)),
    )
}

#[test]
fn polling_a_quiet_running_command_is_bounded_by_time_not_rounds() {
    let clock = trogonai_harness_host::memory::FixedClock::new();
    let mut progress = waiting_progress(std::time::Duration::from_secs(60));
    assert!(matches!(poll(), ToolObservation::Pending { .. }));
    for round in 0..13 {
        progress.observe(poll());
        progress.finish_step(&clock);
        assert_eq!(progress.ending(), None, "round {round}");
        clock.advance(std::time::Duration::from_secs(5));
    }
    progress.observe(poll());
    progress.finish_step(&clock);
    let ending = progress.ending().expect("the wait limit has passed");
    assert_eq!(
        ending,
        ProgressEnding::LiveOperationWaitExceeded {
            operation: LiveOperation::Shell(Some(
                trogonai_harness_tools::shell::ShellEvidence::parse(&shell_output(
                    "running",
                    Some("shell-r"),
                    0,
                    "x.bin"
                ))
                .unwrap()
                .session()
                .cloned()
                .unwrap()
            )),
            limit: LiveWaitLimit::new(std::time::Duration::from_secs(60)),
        }
    );
    assert!(ending.notice().contains("shell session shell-r"), "{}", ending.notice());
    assert!(!ending.notice().contains("observable evidence"));
}

#[test]
fn steering_restarts_a_wait_on_a_running_command() {
    let clock = trogonai_harness_host::memory::FixedClock::new();
    let mut progress = waiting_progress(std::time::Duration::from_secs(10));
    progress.observe(poll());
    progress.finish_step(&clock);
    clock.advance(std::time::Duration::from_secs(9));
    progress.accept_steering();
    progress.observe(poll());
    progress.finish_step(&clock);
    clock.advance(std::time::Duration::from_secs(9));
    progress.observe(poll());
    progress.finish_step(&clock);
    assert_eq!(progress.ending(), None);
}

#[test]
fn a_silent_stall_still_ends_at_the_configured_limit() {
    let mut progress = ToolProgress::new(ToolProgressPolicy::DEFAULT.without_stall_reminder());
    for round in 0..=8 {
        progress.observe(settled(0));
        assert_eq!(step(&mut progress).is_some(), round == 8);
        assert_eq!(progress.take_warning(), None);
    }
}
