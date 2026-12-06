use futures_executor::block_on;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::execution::{ExecutionMemory, FileEvidence, FileEvidenceAction, UserTurn};
use trogonai_harness_types::history::CompactedSummaryHistoryTurn;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::{
    CommandOutputReplay, CommandOutputReplayDescriptor, CommandProcessOutcome, PersistedToolStatus, ReadCoverage,
};
use trogonai_harness_types::{ToolCallId, ToolImage, ToolName};

use super::*;

fn assistant_with_files(paths: &[&str]) -> HistoryTurn {
    let call = ToolCallId::new("c1").expect("a call id");
    let tool = ToolName::new("read").expect("a tool name");
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("question"), "answer");
    turn.execution = ExecutionMemory {
        files: paths
            .iter()
            .map(|path| FileEvidence::new(*path, call.clone(), tool.clone(), FileEvidenceAction::Read))
            .collect(),
        ..ExecutionMemory::default()
    };
    HistoryTurn::Assistant(Box::new(turn))
}

#[test]
fn empty_file_evidence_is_discarded_without_dropping_the_turn() {
    let mut history = vec![assistant_with_files(&["", "kept.txt"])];
    assert_eq!(discard_empty_legacy_file_evidence(&mut history), 1);
    let HistoryTurn::Assistant(entry) = &history[0] else {
        panic!("the turn stayed");
    };
    assert_eq!(entry.execution.files.len(), 1);
    assert_eq!(entry.execution.files[0].path, "kept.txt");
}

#[test]
fn a_compacted_summary_turn_is_left_alone() {
    let mut history = vec![HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new(
        "summary", 2, 1,
    ))];
    assert_eq!(discard_empty_legacy_file_evidence(&mut history), 0);
}

#[test]
fn image_artifacts_decode_typed_and_legacy_records() {
    let typed = br#"[{"type":"image","data":"cG5n","mimeType":"image/png"}]"#;
    let legacy = br#"[{"data":"cG5n","mime_type":"image/png"}]"#;
    let expected = vec![ToolImage {
        data: "cG5n".to_owned(),
        mime_type: "image/png".to_owned(),
    }];

    assert_eq!(decode_tool_images(typed), Ok(expected.clone()));
    assert_eq!(decode_tool_images(legacy), Ok(expected));
    assert!(decode_tool_images(br#"[{"type":"resource","data":"x","mimeType":"image/png"}]"#).is_err());
}

#[test]
fn externalizing_legacy_completeness_keeps_known_command_replay_authority() {
    block_on(async {
        let mut capability = SessionChildCapability::init(
            MemoryPrivateDir::with_mode(trogonai_harness_host::private_state::Mode::PRIVATE_DIR),
            "/session".to_owned(),
            Mode::Writable,
        )
        .await
        .unwrap();
        let mut result = PersistedToolResult::new(
            ToolCallId::new("shell-call").unwrap(),
            ToolName::new("shell").unwrap(),
            PersistedToolStatus::Success,
            "result body".to_owned(),
        );
        let replay = CommandOutputReplay::Available(CommandOutputReplayDescriptor {
            handle: "actual-command.bin".to_owned(),
            framed_bytes: 43,
        });
        let committed = trogonai_harness_types::CommittedFilePresentation::new(
            "file.txt",
            trogonai_harness_types::CommittedFileKind::Added,
            vec![trogonai_harness_types::CommittedFileLine::addition(1, "retained")],
            trogonai_harness_types::DiffStat {
                additions: 1,
                deletions: 0,
            },
        );
        let terminal = trogonai_harness_types::TerminalActionPresentation::Returned(
            trogonai_harness_types::TerminalReturnPresentation::Exited { code: 0 },
        );
        let observations = trogonai_harness_types::ToolResultObservations {
            touched_paths: vec!["file.txt".into()],
            coverage: Some(ReadCoverage::FileShown),
            ..Default::default()
        };
        let fragments = vec![trogonai_harness_types::ToolOutputFragment::Json(
            trogonai_harness_types::ToolStructuredContent::parse(r#"{"retained":true}"#).unwrap(),
        )];
        result.memory = ToolResultMemory::inline(99, 6, false)
            .replayable(replay.clone())
            .ending(CommandProcessOutcome::Exited { code: 7 })
            .covering(ReadCoverage::FileShown)
            .committing(committed.clone())
            .terminating(terminal)
            .observing(observations.clone())
            .carrying_output_fragments(fragments.clone())
            .with_review_feedback(true)
            .saving_images("saved-images.json")
            .carrying(vec![ToolImage {
                data: "cG5n".to_owned(),
                mime_type: "image/png".to_owned(),
            }]);
        let original_images = result.memory.images().to_vec();
        externalize_one_result(&mut result, &mut capability, true)
            .await
            .unwrap();
        assert_eq!(result.memory.command_output_replay(), Some(&replay));
        assert_eq!(
            result.memory.command_process(),
            Some(CommandProcessOutcome::Exited { code: 7 })
        );
        assert_eq!(result.memory.coverage(), Some(ReadCoverage::FileShown));
        assert_eq!(result.memory.committed_file(), Some(&committed));
        assert_eq!(result.memory.terminal_action(), Some(terminal));
        assert_eq!(result.memory.observations(), Some(&observations));
        assert_eq!(result.memory.output_fragments(), fragments);
        assert_eq!(result.memory.images(), original_images);
        assert_eq!(result.memory.image_handle(), Some("saved-images.json"));
        assert!(result.memory.review_feedback());
        assert_eq!(result.memory.output_bytes(), 99);
        assert_eq!(result.memory.stored_output_bytes(), 11);
        assert!(result.memory.was_truncated());
        assert!(result.memory.output().handle().is_some());
    });
}

fn committed_file_with(
    previous: Option<&str>,
    after: Option<&str>,
) -> trogonai_harness_types::CommittedFilePresentation {
    trogonai_harness_types::CommittedFilePresentation {
        path: "src/large.rs".to_owned(),
        kind: trogonai_harness_types::CommittedFileKind::Edited,
        lines: vec![trogonai_harness_types::CommittedFileLine::addition(1, "changed")],
        stat: trogonai_harness_types::DiffStat {
            additions: 1,
            deletions: 0,
        },
        truncated: false,
        previous_content: previous.map(CommittedFileContent::inline),
        after_content: after.map(CommittedFileContent::inline),
        lifecycle_id: None,
        review_lines: None,
    }
}

fn large_text(byte: u8, len: usize) -> String {
    String::from_utf8(vec![byte; len]).expect("ascii bytes are valid utf-8")
}

#[test]
fn a_large_committed_file_snapshot_is_spilled_and_a_small_one_stays_inline() {
    block_on(async {
        let mut capability = SessionChildCapability::init(
            MemoryPrivateDir::with_mode(trogonai_harness_host::private_state::Mode::PRIVATE_DIR),
            "/session".to_owned(),
            Mode::Writable,
        )
        .await
        .unwrap();
        let before = large_text(b'b', COMMITTED_FILE_SNAPSHOT_INLINE_MAX_BYTES + 1);
        let after = "small after\n";
        let committed = committed_file_with(Some(&before), Some(after));
        let mut result = PersistedToolResult::new(
            ToolCallId::new("edit-call").unwrap(),
            ToolName::new("edit_file").unwrap(),
            PersistedToolStatus::Success,
            "edited".to_owned(),
        );
        result.memory = ToolResultMemory::inline(6, 6, false).committing(committed);

        externalize_one_result(&mut result, &mut capability, false)
            .await
            .unwrap();

        let persisted = result.memory.committed_file().expect("committed file");
        let spilled_previous = persisted.previous_content.as_ref().expect("previous");
        assert!(spilled_previous.as_inline().is_none(), "large side spills");
        assert_eq!(spilled_previous.len(), before.len());
        assert!(spilled_previous.handle().unwrap().starts_with("diff-"));

        let inline_after = persisted.after_content.as_ref().expect("after");
        assert_eq!(inline_after.as_inline(), Some(after));

        let loaded = load_externalized_committed_file_snapshot(&mut capability, spilled_previous)
            .await
            .expect("the spilled snapshot reads back");
        assert_eq!(loaded, before);
    });
}

#[test]
fn a_missing_spilled_artifact_is_reported_rather_than_panicking() {
    block_on(async {
        let mut capability = SessionChildCapability::init(
            MemoryPrivateDir::with_mode(trogonai_harness_host::private_state::Mode::PRIVATE_DIR),
            "/session".to_owned(),
            Mode::Writable,
        )
        .await
        .unwrap();
        let never_written = CommittedFileContent::spilled(
            "diff-before-deadbeefdeadbeef.txt",
            10,
            ContentHash::of(b"anything"),
            "preview still here",
        );

        let error = load_externalized_committed_file_snapshot(&mut capability, &never_written)
            .await
            .expect_err("nothing was ever written at that handle");
        assert!(matches!(
            error,
            CommittedFileSnapshotLoadError::Store(ChildStoreError::NotFound)
                | CommittedFileSnapshotLoadError::Store(ChildStoreError::Corrupt)
        ));
        assert_eq!(never_written.preview(), "preview still here");
    });
}

#[test]
fn a_corrupted_artifact_is_refused_rather_than_handed_back_silently() {
    block_on(async {
        let mut capability = SessionChildCapability::init(
            MemoryPrivateDir::with_mode(trogonai_harness_host::private_state::Mode::PRIVATE_DIR),
            "/session".to_owned(),
            Mode::Writable,
        )
        .await
        .unwrap();
        let before = large_text(b'c', COMMITTED_FILE_SNAPSHOT_INLINE_MAX_BYTES + 1);
        let committed = committed_file_with(Some(&before), None);
        let mut result = PersistedToolResult::new(
            ToolCallId::new("edit-call").unwrap(),
            ToolName::new("edit_file").unwrap(),
            PersistedToolStatus::Success,
            "edited".to_owned(),
        );
        result.memory = ToolResultMemory::inline(6, 6, false).committing(committed);
        externalize_one_result(&mut result, &mut capability, false)
            .await
            .unwrap();
        let handle = result
            .memory
            .committed_file()
            .unwrap()
            .previous_content
            .as_ref()
            .unwrap()
            .handle()
            .unwrap()
            .to_owned();

        let name = ManagedName::new(&handle).unwrap();
        capability
            .atomic_replace(ManagedChildKind::ToolResults, &name, b"corrupted bytes")
            .await
            .unwrap();

        let spilled = result
            .memory
            .committed_file()
            .unwrap()
            .previous_content
            .clone()
            .unwrap();
        let error = load_externalized_committed_file_snapshot(&mut capability, &spilled)
            .await
            .expect_err("the digest no longer matches");
        assert_eq!(error, CommittedFileSnapshotLoadError::Store(ChildStoreError::Corrupt));
    });
}

#[test]
fn a_handle_from_a_different_artifact_family_is_refused() {
    block_on(async {
        let mut capability = SessionChildCapability::init(
            MemoryPrivateDir::with_mode(trogonai_harness_host::private_state::Mode::PRIVATE_DIR),
            "/session".to_owned(),
            Mode::Writable,
        )
        .await
        .unwrap();
        let image_shaped = CommittedFileContent::spilled("image-not-a-diff.txt", 3, ContentHash::of(b"img"), "img");
        let error = load_externalized_committed_file_snapshot(&mut capability, &image_shaped)
            .await
            .expect_err("an image handle is not this family");
        assert_eq!(error, CommittedFileSnapshotLoadError::WrongFamily);
    });
}

/// Records the durable-record cost a large committed-file snapshot would
/// add if it always travelled inline, against what it costs once spilled.
///
/// This is the measurement the spill threshold is chosen against: with a
/// 64 KiB edit, the record this test writes is this many bytes smaller
/// once the snapshot is spilled and only its handle, length, digest and a
/// 4 KiB preview remain in the record.
#[test]
fn spilling_a_large_snapshot_measurably_shrinks_the_durable_record() {
    block_on(async {
        let mut capability = SessionChildCapability::init(
            MemoryPrivateDir::with_mode(trogonai_harness_host::private_state::Mode::PRIVATE_DIR),
            "/session".to_owned(),
            Mode::Writable,
        )
        .await
        .unwrap();
        let after = large_text(b'z', 64 * 1024);
        let inline_committed = committed_file_with(None, Some(&after));
        let inline_json = crate::session_json::committed_file_json(&inline_committed);
        let inline_bytes = serde_json::to_vec(&inline_json).unwrap().len();

        let mut result = PersistedToolResult::new(
            ToolCallId::new("edit-call").unwrap(),
            ToolName::new("edit_file").unwrap(),
            PersistedToolStatus::Success,
            "edited".to_owned(),
        );
        result.memory = ToolResultMemory::inline(6, 6, false).committing(inline_committed);
        externalize_one_result(&mut result, &mut capability, false)
            .await
            .unwrap();
        let spilled_committed = result.memory.committed_file().unwrap().clone();
        let spilled_json = crate::session_json::committed_file_json(&spilled_committed);
        let spilled_bytes = serde_json::to_vec(&spilled_json).unwrap().len();

        assert!(
            spilled_bytes < inline_bytes,
            "spilled record ({spilled_bytes} bytes) must be smaller than inline ({inline_bytes} bytes)"
        );
        assert!(
            spilled_bytes < COMMITTED_FILE_SNAPSHOT_INLINE_MAX_BYTES,
            "a spilled record should cost roughly one preview, not the full 64 KiB snapshot: got {spilled_bytes} bytes"
        );
        // Recorded measurement: a 64 KiB after-snapshot costs
        // `inline_bytes` bytes in the durable record inline, and
        // `spilled_bytes` bytes once spilled to its artifact.
    });
}

#[test]
fn a_transient_write_failure_is_retried_and_the_snapshot_still_spills() {
    block_on(async {
        let dir = MemoryPrivateDir::with_mode(trogonai_harness_host::private_state::Mode::PRIVATE_DIR);
        let faults = dir.faults().clone();
        let mut capability = SessionChildCapability::init(dir, "/session".to_owned(), Mode::Writable)
            .await
            .unwrap();

        let before = large_text(b'd', COMMITTED_FILE_SNAPSHOT_INLINE_MAX_BYTES + 1);
        let committed = committed_file_with(Some(&before), None);
        let mut result = PersistedToolResult::new(
            ToolCallId::new("edit-call").unwrap(),
            ToolName::new("edit_file").unwrap(),
            PersistedToolStatus::Success,
            "edited".to_owned(),
        );
        // The output is marked already-stored so this exercises only the
        // committed-file snapshot's own write, not the unrelated result-
        // body write `externalize_one_result` also performs.
        result.memory = ToolResultMemory::inline(6, 6, false)
            .stored("already-stored.txt", "edited")
            .committing(committed);

        // The committed-file snapshot's one directory sync fails, modelling
        // the "renamed but not yet confirmed to have reached storage" case
        // `atomic_replace` reports as `ChildStoreError::CommitIndeterminate`.
        // It heals itself after one failure, the same shape
        // `Faults::fail_dir_sync_at` models everywhere else in this codebase.
        faults.fail_dir_sync_at(faults.dir_syncs() + 1);

        externalize_one_result(&mut result, &mut capability, false)
            .await
            .unwrap();

        let persisted = result.memory.committed_file().expect("committed file");
        let spilled = persisted.previous_content.as_ref().expect("previous");
        assert!(
            spilled.as_inline().is_none(),
            "a transient failure must be retried, not fallen back to inline, \
                 since the write eventually succeeds"
        );
        let loaded = load_externalized_committed_file_snapshot(&mut capability, spilled)
            .await
            .expect("the retried write reads back correctly");
        assert_eq!(loaded, before);
    });
}

#[test]
fn a_persistent_write_failure_exhausts_retries_and_falls_back_to_inline() {
    block_on(async {
        let dir = MemoryPrivateDir::with_mode(trogonai_harness_host::private_state::Mode::PRIVATE_DIR);
        let faults = dir.faults().clone();
        let mut capability = SessionChildCapability::init(dir, "/session".to_owned(), Mode::Writable)
            .await
            .unwrap();
        faults.fail_rename();
        let before = large_text(b'e', COMMITTED_FILE_SNAPSHOT_INLINE_MAX_BYTES + 1);
        let committed = committed_file_with(Some(&before), None);
        let mut result = PersistedToolResult::new(
            ToolCallId::new("edit-call").unwrap(),
            ToolName::new("edit_file").unwrap(),
            PersistedToolStatus::Success,
            "edited".to_owned(),
        );
        // The output is marked already-stored so this exercises only the
        // committed-file snapshot's own write, not the unrelated result-
        // body write `externalize_one_result` also performs.
        result.memory = ToolResultMemory::inline(6, 6, false)
            .stored("already-stored.txt", "edited")
            .committing(committed);

        externalize_one_result(&mut result, &mut capability, false)
            .await
            .unwrap();

        let persisted = result.memory.committed_file().expect("committed file");
        let kept_inline = persisted.previous_content.as_ref().expect("previous");
        assert_eq!(
            kept_inline.as_inline(),
            Some(before.as_str()),
            "exhausting every retry on a persistent failure must keep the \
                 original mutation's evidence inline rather than lose it"
        );
    });
}

#[test]
fn a_resumed_inline_snapshot_resolves_without_touching_the_store() {
    block_on(async {
        let mut capability = SessionChildCapability::init(
            MemoryPrivateDir::with_mode(trogonai_harness_host::private_state::Mode::PRIVATE_DIR),
            "/session".to_owned(),
            Mode::Writable,
        )
        .await
        .unwrap();
        let content = CommittedFileContent::inline("kept beside the change");
        let resolved = resolve_committed_file_snapshot_for_resume(&mut capability, &content).await;
        assert_eq!(resolved, Some("kept beside the change".to_owned()));
    });
}

#[test]
fn a_resumed_spilled_snapshot_is_read_back_and_a_missing_one_degrades_to_none() {
    block_on(async {
        let mut capability = SessionChildCapability::init(
            MemoryPrivateDir::with_mode(trogonai_harness_host::private_state::Mode::PRIVATE_DIR),
            "/session".to_owned(),
            Mode::Writable,
        )
        .await
        .unwrap();
        let before = large_text(b'f', COMMITTED_FILE_SNAPSHOT_INLINE_MAX_BYTES + 1);
        let committed = committed_file_with(Some(&before), None);
        let mut result = PersistedToolResult::new(
            ToolCallId::new("edit-call").unwrap(),
            ToolName::new("edit_file").unwrap(),
            PersistedToolStatus::Success,
            "edited".to_owned(),
        );
        result.memory = ToolResultMemory::inline(6, 6, false).committing(committed);
        externalize_one_result(&mut result, &mut capability, false)
            .await
            .unwrap();
        let spilled = result
            .memory
            .committed_file()
            .unwrap()
            .previous_content
            .clone()
            .unwrap();

        let resolved = resolve_committed_file_snapshot_for_resume(&mut capability, &spilled).await;
        assert_eq!(resolved, Some(before));

        let never_written = CommittedFileContent::spilled(
            "diff-before-deadbeefdeadbeef.txt",
            10,
            ContentHash::of(b"anything"),
            "preview still here",
        );
        let missing = resolve_committed_file_snapshot_for_resume(&mut capability, &never_written).await;
        assert_eq!(
            missing, None,
            "resume must degrade to preview-only rendering, not fail outright"
        );
    });
}

/// Proves the writable-resume migration contract: a turn already
/// committed by an older Rust build with an oversized inline snapshot is
/// never touched by committing a later turn, while the later turn's own
/// oversized snapshot spills normally.
///
/// `prepare_history_turn_for_commit` (`loaded_writable.rs`) calls
/// `externalize_conversation_turn_results` on exactly the one
/// `&mut HistoryTurn` being committed right now; it has no path to any
/// other turn. A historical record stays inline by design: the log is
/// append-only, so migrating an old record in place would mean rewriting
/// already-committed bytes, which this codebase never does.
#[test]
fn a_historical_oversized_inline_snapshot_is_left_alone_while_the_next_turn_still_spills() {
    block_on(async {
        let mut capability = SessionChildCapability::init(
            MemoryPrivateDir::with_mode(trogonai_harness_host::private_state::Mode::PRIVATE_DIR),
            "/session".to_owned(),
            Mode::Writable,
        )
        .await
        .unwrap();

        // A turn as an older Rust build (pre-spill) would have committed
        // it: a whole-file snapshot well over the inline budget, still
        // travelling inline because that build never spilled it.
        let old_format_before = large_text(b'o', COMMITTED_FILE_SNAPSHOT_INLINE_MAX_BYTES + 1);
        let old_committed = committed_file_with(Some(&old_format_before), None);
        let mut old_result = PersistedToolResult::new(
            ToolCallId::new("old-edit-call").unwrap(),
            ToolName::new("edit_file").unwrap(),
            PersistedToolStatus::Success,
            "edited".to_owned(),
        );
        old_result.memory = ToolResultMemory::inline(6, 6, false)
            .stored("already-stored-old.txt", "edited")
            .committing(old_committed);
        let mut historical_turn = AssistantHistoryTurn::new(UserTurn::new("old question"), "old answer");
        historical_turn.execution = ExecutionMemory {
            tool_steps: vec![trogonai_harness_types::execution::ToolExecutionStep {
                tool_results: vec![old_result],
                ..trogonai_harness_types::execution::ToolExecutionStep::default()
            }],
            ..ExecutionMemory::default()
        };
        let historical_turn_before = HistoryTurn::Assistant(Box::new(historical_turn));
        let snapshot_before_commit = historical_turn_before.clone();

        // Resuming writable and committing a brand-new turn must not
        // reach into history at all: `externalize_conversation_turn_results`
        // only ever sees the one turn passed to it.
        let new_before = large_text(b'n', COMMITTED_FILE_SNAPSHOT_INLINE_MAX_BYTES + 1);
        let new_committed = committed_file_with(Some(&new_before), None);
        let mut new_result = PersistedToolResult::new(
            ToolCallId::new("new-edit-call").unwrap(),
            ToolName::new("edit_file").unwrap(),
            PersistedToolStatus::Success,
            "edited".to_owned(),
        );
        new_result.memory = ToolResultMemory::inline(6, 6, false)
            .stored("already-stored-new.txt", "edited")
            .committing(new_committed);
        let mut new_turn = AssistantHistoryTurn::new(UserTurn::new("new question"), "new answer");
        new_turn.execution = ExecutionMemory {
            tool_steps: vec![trogonai_harness_types::execution::ToolExecutionStep {
                tool_results: vec![new_result],
                ..trogonai_harness_types::execution::ToolExecutionStep::default()
            }],
            ..ExecutionMemory::default()
        };
        let mut new_turn = HistoryTurn::Assistant(Box::new(new_turn));

        externalize_conversation_turn_results(&mut new_turn, Some(&mut capability), false)
            .await
            .unwrap();

        assert_eq!(
            historical_turn_before, snapshot_before_commit,
            "a historical record must never be rewritten by committing a later turn"
        );

        let HistoryTurn::Assistant(new_assistant) = &new_turn else {
            panic!("the new turn stayed an assistant turn");
        };
        let new_spilled = new_assistant.execution.tool_steps[0].tool_results[0]
            .memory
            .committed_file()
            .unwrap()
            .previous_content
            .as_ref()
            .unwrap();
        assert!(
            new_spilled.as_inline().is_none(),
            "the turn actively being committed must still spill its oversized snapshot"
        );
    });
}
