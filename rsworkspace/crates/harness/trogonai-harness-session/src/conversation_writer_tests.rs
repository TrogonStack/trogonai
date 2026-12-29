use std::sync::Arc;
use trogonai_harness_types::external_observation::{ExternalObservation, PersistedExternalObservation};

use futures_executor::block_on;
use trogonai_harness_host::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::execution::{ExecutionMemory, ToolExecutionStep};
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::persisted_result::PersistedToolStatus;

use super::*;
use crate::conversation_event::{
    ArtifactCompleteness, ConversationToolCall, ConversationToolResult, ConversationUser, FinalToolIdentity,
    ToolExecutionProvenance,
};
use crate::log::{create_managed_file, open_managed_file};
use crate::log_markers::{EVENTS_FILE, OpenMode};

fn session_dir() -> Arc<MemoryPrivateDir> {
    MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR)
}

async fn writer_over_empty() -> ConversationWriter {
    let store = session_dir();
    let file = create_managed_file(store.as_ref(), EVENTS_FILE)
        .await
        .expect("create log");
    ConversationWriter::open(file).await.expect("open writer")
}

#[test]
fn conversation_writer_appends_one_durable_line_per_event() {
    block_on(async {
        let mut writer = writer_over_empty().await;
        assert_eq!(
            writer
                .append(
                    10,
                    ConversationEvent::User(ConversationUser {
                        text: "Run the command.".to_owned(),
                        images: Vec::new(),
                        work_id: None,
                        message_id: None,
                        operations: Vec::new(),
                    }),
                )
                .await
                .expect("user"),
            1
        );
        assert_eq!(
            writer
                .append(
                    11,
                    ConversationEvent::ToolCall(ConversationToolCall {
                        call_id: "call-shell".to_owned(),
                        tool_name: "shell".to_owned(),
                        arguments_json: r#"{"command":"printf done"}"#.to_owned(),
                        argument_integrity: trogonai_harness_types::chat::ArgumentIntegrity::Valid,
                        provisional_id: None,
                        issued_as: None,
                        provider_result: None,
                        final_identity: FinalToolIdentity::Valid,
                        provenance: ToolExecutionProvenance::TrogonaiLocal,
                    }),
                )
                .await
                .expect("tool call"),
            2
        );
        assert_eq!(
            writer
                .append(
                    12,
                    ConversationEvent::ToolResult(Box::new(ConversationToolResult {
                        call_id: "call-shell".to_owned(),
                        tool_name: "shell".to_owned(),
                        status: PersistedToolStatus::Success,
                        artifact_ref: "sha256:abc".to_owned(),
                        tool_image_handle: None,
                        output_fragments: Vec::new(),
                        output_bytes: None,
                        stored_bytes: 4,
                        completeness: ArtifactCompleteness::Complete,
                        preview: Some("done".to_owned()),
                        provider_native: false,
                        review_feedback: false,
                        created_at_ms: 0,
                        permission_feedback: Vec::new(),
                        committed_file_presentation: None,
                        command_replay_ref: None,
                        command_replay_bytes: None,
                        command_process_presentation: None,
                        terminal_action_presentation: None,
                    })),
                )
                .await
                .expect("tool result"),
            3
        );
        assert_eq!(writer.pending_tool_call_count(), 0);
        let bytes = writer.read_committed().await.expect("bytes");
        assert_eq!(bytes.iter().filter(|byte| **byte == b'\n').count(), 3);
        assert!(!String::from_utf8_lossy(&bytes).contains("commit.pending"));
    });
}

#[test]
fn conversation_writer_flattens_a_canonical_history_turn() {
    block_on(async {
        let mut writer = writer_over_empty().await;
        writer
            .append_history_turn(
                10,
                &HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
                    definition: None,
                    user: trogonai_harness_types::UserTurn::new("question"),
                    assistant: "answer".to_owned(),
                    execution: ExecutionMemory {
                        tool_steps: vec![ToolExecutionStep::new(vec![], vec![])],
                        ..ExecutionMemory::default()
                    },
                    provider_replay: None,
                })),
            )
            .await
            .expect("history turn");
        assert_eq!(writer.last_seq(), 3);
        assert!(!writer.turn_open());
    });
}

#[test]
fn conversation_writer_repairs_only_a_partial_final_record_and_continues() {
    block_on(async {
        let store = session_dir();
        {
            let file = create_managed_file(store.as_ref(), EVENTS_FILE).await.expect("create");
            let mut writer = ConversationWriter::open(file).await.expect("open");
            writer
                .append_history_turn(
                    10,
                    &HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
                        definition: None,
                        user: trogonai_harness_types::UserTurn::new("first"),
                        assistant: "answer".to_owned(),
                        execution: ExecutionMemory::default(),
                        provider_replay: None,
                    })),
                )
                .await
                .expect("first turn");
        }
        let valid_bytes = {
            let file = open_managed_file(store.as_ref(), EVENTS_FILE, OpenMode::ReadOnly)
                .await
                .expect("read");
            file_length(file.as_ref()).await.expect("size")
        };
        {
            let mut file = open_managed_file(store.as_ref(), EVENTS_FILE, OpenMode::Writable)
                .await
                .expect("rw");
            file.write_at(valid_bytes, b"{\"schema_version\":1")
                .await
                .expect("partial write");
            file.sync().await.expect("sync");
        }
        let file = open_managed_file(store.as_ref(), EVENTS_FILE, OpenMode::Writable)
            .await
            .expect("reopen");
        let mut resumed = ConversationWriter::open(file).await.expect("resume");
        assert_eq!(resumed.last_seq(), 3);
        assert_eq!(resumed.committed_bytes(), valid_bytes);
        resumed
            .append_history_turn(
                11,
                &HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
                    definition: None,
                    user: trogonai_harness_types::UserTurn::new("continued"),
                    assistant: "done".to_owned(),
                    execution: ExecutionMemory::default(),
                    provider_replay: None,
                })),
            )
            .await
            .expect("continue");
        assert_eq!(resumed.last_seq(), 6);
    });
}

#[test]
fn a_writer_whose_log_is_unchanged_confirms_without_writing() {
    block_on(async {
        let mut writer = writer_over_empty().await;
        writer
            .append_history_turn(
                10,
                &HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
                    definition: None,
                    user: trogonai_harness_types::UserTurn::new("question"),
                    assistant: "answer".to_owned(),
                    execution: ExecutionMemory::default(),
                    provider_replay: None,
                })),
            )
            .await
            .expect("history turn");
        let committed = writer.committed_bytes();

        writer.confirm_unchanged().await.expect("still the writer");

        assert_eq!(writer.committed_bytes(), committed);
        assert_eq!(writer.read_committed().await.expect("bytes").len() as u64, committed);
        assert_eq!(writer.failure(), None);
    });
}

#[test]
fn a_writer_whose_log_another_writer_grew_fails_and_stays_failed() {
    block_on(async {
        let store = session_dir();
        let file = create_managed_file(store.as_ref(), EVENTS_FILE).await.expect("create");
        let mut writer = ConversationWriter::open(file).await.expect("open");
        {
            let mut other = open_managed_file(store.as_ref(), EVENTS_FILE, OpenMode::Writable)
                .await
                .expect("another handle");
            other
                .write_at(0, b"{\"schema_version\":1}\n")
                .await
                .expect("another writer's line");
            other.sync().await.expect("sync");
        }

        let changed = writer.confirm_unchanged().await;

        assert!(matches!(changed, Err(ConversationWriterError::SessionWriterChanged)));
        assert_eq!(writer.failure(), Some(ConversationWriterFailure::SessionWriterChanged));
        assert!(matches!(
            writer
                .append(
                    10,
                    ConversationEvent::User(ConversationUser {
                        text: "late".to_owned(),
                        images: Vec::new(),
                        work_id: None,
                        message_id: None,
                        operations: Vec::new(),
                    }),
                )
                .await,
            Err(ConversationWriterError::SessionWriterChanged)
        ));
    });
}

#[test]
fn legacy_batches_refuse_partial_or_premature_coverage() {
    let values = (0..2)
        .map(|index| PersistedExternalObservation {
            observation: ExternalObservation {
                producer: "producer".into(),
                subscription: "watch".into(),
                generation: 1,
                delivery: format!("delivery-{index}"),
                position: index + 1,
                text: "data".into(),
            },
            after_tool_steps: index as usize,
        })
        .collect::<Vec<_>>();
    let event = ConversationEvent::ExternalObservations(values);
    for (count, steps) in [(1, 0), (1, 1), (2, 0)] {
        assert_eq!(
            ConversationProgress::default().observe(
                2,
                &event,
                Some(ContextHistoryCut {
                    external_observations: count,
                    tool_steps: steps,
                    ..ContextHistoryCut::default()
                })
            ),
            Err(ConversationWriterError::InvalidContextHistoryStart)
        );
    }
    let mut progress = ConversationProgress::default();
    progress.observe(2, &event, None).unwrap();
    assert_eq!(progress.point.external_observations, 2);
    progress
        .observe(
            3,
            &ConversationEvent::TurnCompleted(crate::conversation_event::ConversationTurnCompleted {
                definition: None,
                files: vec![],
                turn_summary: None,
            }),
            Some(ContextHistoryCut {
                turns: 1,
                ..ContextHistoryCut::default()
            }),
        )
        .unwrap();
    assert_eq!(progress.point.external_observations, 0);
    assert!(progress.reached);
    assert_eq!(progress.coverage, 3);
}

fn turn_with_context() -> HistoryTurn {
    use trogonai_harness_types::context_note::{
        CapturedRuntimeContext, ContextNote, ContextNoteKind, PersistedContextNote,
    };
    let mut turn = AssistantHistoryTurn::new(trogonai_harness_types::UserTurn::new("question"), "done");
    turn.execution.initial_runtime_context = Some(CapturedRuntimeContext {
        fixed: vec!["initial".into()],
        current: vec![],
    });
    turn.execution.tool_steps = vec![
        ToolExecutionStep::default().said("first"),
        ToolExecutionStep::default().said("second"),
    ];
    turn.execution.context_notes = ["opening", "covered", "retained"]
        .into_iter()
        .enumerate()
        .map(|(after_tool_steps, text)| PersistedContextNote {
            after_tool_steps,
            note: ContextNote {
                kind: ContextNoteKind::StepStatus,
                sources: vec![],
                text: text.into(),
            },
        })
        .collect();
    HistoryTurn::Assistant(Box::new(turn))
}

#[test]
fn history_window_reopens_context_on_either_side_of_checkpoint_coverage() {
    use crate::conversation_replay::{load_conversation_archive_from_text, replay_conversation_history};
    block_on(async {
        for early in [true, false] {
            let store = session_dir();
            let file = create_managed_file(store.as_ref(), EVENTS_FILE).await.expect("create");
            let mut writer = ConversationWriter::open(file).await.expect("open");
            let original = turn_with_context();
            let mut events = Vec::new();
            append_history_turn_conversation_events(&mut events, &original).expect("events");
            let context = events.remove(1);
            assert!(matches!(context, ConversationEvent::ContextState(_)));
            writer.append(1, events.remove(0)).await.expect("user");
            if early {
                writer.append(2, context.clone()).await.expect("early context");
            }
            writer.append(3, events.remove(0)).await.expect("first step");
            if !early {
                writer.append(4, context).await.expect("late context");
            }
            writer.append(5, events.remove(0)).await.expect("second step");
            let cut = ContextHistoryCut {
                tool_steps: 1,
                ..Default::default()
            };
            writer
                .append_context_compaction(6, CompactedSummaryHistoryTurn::new("summary", 1, 1), None, Some(cut))
                .await
                .expect("checkpoint");
            drop(writer);
            let file = open_managed_file(store.as_ref(), EVENTS_FILE, OpenMode::Writable)
                .await
                .expect("reopen");
            let mut writer = ConversationWriter::open(file).await.expect("open checkpoint");
            assert!(writer.turn_open());
            let retained =
                context_history::context_history_range(std::slice::from_ref(&original), cut, None).expect("retained");
            writer.append_history_turn(7, &retained[0]).await.expect("finish");
            drop(writer);
            let file = open_managed_file(store.as_ref(), EVENTS_FILE, OpenMode::Writable)
                .await
                .expect("reopen finished");
            let writer = ConversationWriter::open(file).await.expect("completed journal");
            let text = String::from_utf8(writer.read_committed().await.expect("journal")).expect("text");
            let length = text.len() as u64;
            assert_eq!(text.matches("context_state").count(), 1);
            let (history, _, _) = replay_conversation_history(&text, length, None).expect("current view");
            assert_eq!(history[1], retained[0]);
            let archive = load_conversation_archive_from_text(&text, length, false).expect("archive");
            assert_eq!(archive.last(), Some(&original));
        }
    });
}

#[test]
fn history_window_incremental_writer_records_the_opening_snapshot_and_absolute_note_offsets_once() {
    use crate::conversation_replay::replay_conversation_history;
    block_on(async {
        for early in [false, true] {
            let store = session_dir();
            let file = create_managed_file(store.as_ref(), EVENTS_FILE).await.expect("create");
            let mut writer = ConversationWriter::open(file).await.expect("open");
            let original = turn_with_context();
            let mut events = Vec::new();
            append_history_turn_conversation_events(&mut events, &original).expect("events");
            for event in events.into_iter().take(3) {
                if early || !matches!(event, ConversationEvent::ContextState(_)) {
                    writer.append(1, event).await.expect("prefix");
                }
            }
            writer.append_history_turn(2, &original).await.expect("finish");
            drop(writer);
            let file = open_managed_file(store.as_ref(), EVENTS_FILE, OpenMode::Writable)
                .await
                .expect("reopen");
            let writer = ConversationWriter::open(file).await.expect("open");
            let text = String::from_utf8(writer.read_committed().await.expect("read")).expect("text");
            let (history, _, _) = replay_conversation_history(&text, text.len() as u64, None).expect("replay");
            assert_eq!(history, [original]);
        }
    });
}

#[test]
fn history_window_late_context_after_reopen_is_rebased_once_for_an_interrupted_turn() {
    use crate::conversation_replay::{load_conversation_archive_from_text, replay_conversation_history};
    use trogonai_harness_types::history::InterruptedHistoryTurn;
    block_on(async {
        let store = session_dir();
        let file = create_managed_file(store.as_ref(), EVENTS_FILE).await.expect("create");
        let mut writer = ConversationWriter::open(file).await.expect("open");
        let mut interrupted = InterruptedHistoryTurn::cancelled(trogonai_harness_types::UserTurn::new("question"));
        interrupted.execution = turn_with_context().execution().expect("execution").clone();
        interrupted.execution.context_notes.drain(..2);
        interrupted.execution.initial_runtime_context = None;
        let original = HistoryTurn::Interrupted(Box::new(interrupted));
        let mut events = Vec::new();
        append_history_turn_conversation_events(&mut events, &original).expect("events");
        writer.append(1, events.remove(0)).await.expect("user");
        writer.append(2, events.remove(1)).await.expect("first step");
        let cut = ContextHistoryCut {
            tool_steps: 1,
            ..Default::default()
        };
        writer
            .append_context_compaction(3, CompactedSummaryHistoryTurn::new("summary", 1, 1), None, Some(cut))
            .await
            .expect("checkpoint");
        drop(writer);
        let file = open_managed_file(store.as_ref(), EVENTS_FILE, OpenMode::Writable)
            .await
            .expect("reopen");
        let mut writer = ConversationWriter::open(file).await.expect("open checkpoint");
        let retained =
            context_history::context_history_range(std::slice::from_ref(&original), cut, None).expect("retained");
        writer.append_history_turn(4, &retained[0]).await.expect("finish");
        let text = String::from_utf8(writer.read_committed().await.expect("read")).expect("text");
        let length = text.len() as u64;
        let (history, _, _) = replay_conversation_history(&text, length, None).expect("replay");
        assert_eq!(history[1], retained[0]);
        let archive = load_conversation_archive_from_text(&text, length, false).expect("archive");
        assert_eq!(archive.last(), Some(&original));
    });
}
