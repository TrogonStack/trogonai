//! Transcript runtime tests.

#![allow(clippy::expect_used, clippy::panic)]

use trogonai_harness_render::footer_viewport::FooterViewport;
use trogonai_harness_render::frame_layout::CommittedLayoutSnapshot;
use trogonai_harness_render::frame_types::FrameRect;
use trogonai_harness_render::paint_plan::{FrameInvalidationRange, FrameInvalidationReason};
use trogonai_harness_render::transcript_blocks::{
    RawEntryClass, Styles, TranscriptBlockKind, TranscriptEntry, render_entries_to_bytes,
};
use trogonai_harness_render::transcript_runtime::{TranscriptRuntime, TranscriptRuntimeError};
use trogonai_harness_render::transcript_store::{TranscriptStore, TranscriptStoreError};
use trogonai_harness_render::viewport_selection::ViewportSelection;
use trogonai_harness_render::visual_layout::SkillTokenSpan;
use trogonai_harness_terminal::engine::Grid;
use trogonai_harness_tooling::command_output::Stream;
use trogonai_harness_types::{
    FinishedTool, Layout, NoticeTone, NoticeVisibility, ProvisionalTool, SemanticNotice, Span, StartedTool, StepId,
    ToolActivityKind, ToolCallId, ToolLifecycleEvent, ToolLifecycleId, ToolName, ToolOutcome, ToolOutcomeKind,
    ToolPresentationGroupId, TurnFinished, TurnId, TurnPresentationOutcome, UserTurn,
};

#[test]
fn tail_assistant_segments_returns_only_a_trailing_assistant() {
    let mut runtime = TranscriptRuntime::default();

    assert!(runtime.tail_assistant_segments().is_none());

    runtime.append_raw_bytes_entry(b"banner");
    assert!(runtime.tail_assistant_segments().is_none());

    let assistant_id = runtime.append_assistant_turn_entry();
    runtime
        .lookup_assistant_segments(assistant_id)
        .expect("assistant entry")
        .text
        .extend_from_slice(b"tok1");
    assert_eq!(
        runtime.tail_assistant_segments().expect("trailing assistant").text,
        b"tok1"
    );

    runtime.append_raw_bytes_entry(b"later");
    assert!(runtime.tail_assistant_segments().is_none());
}

#[test]
fn lookup_assistant_segments_resolves_assistants_and_rejects_other_entries() {
    let mut runtime = TranscriptRuntime::default();
    let user_id = runtime.append_user_turn_owned(UserTurn::new("hello"));
    let assistant_id = runtime.append_assistant_turn_entry();
    runtime
        .lookup_assistant_segments(assistant_id)
        .expect("assistant entry")
        .text
        .extend_from_slice(b"tok");
    let raw_id = runtime.append_raw_bytes_entry(b"banner");

    assert_eq!(
        runtime
            .lookup_assistant_segments(assistant_id)
            .expect("assistant entry")
            .text,
        b"tok"
    );
    assert!(runtime.lookup_assistant_segments(raw_id).is_none());
    assert!(runtime.lookup_assistant_segments(user_id).is_none());
    assert!(runtime.lookup_assistant_segments(u32::MAX).is_none());
    assert!(matches!(
        runtime.entries().get(1),
        Some(TranscriptEntry::AssistantTurn { id, .. }) if *id == assistant_id
    ));
}

#[test]
fn append_helpers_share_one_monotonic_identity_sequence() {
    let mut runtime = TranscriptRuntime::default();

    let raw_id = runtime.append_raw_bytes_entry(b"banner");
    let user_id = runtime.append_user_turn_owned(UserTurn::new("hello"));
    let assistant_id = runtime.append_assistant_turn_entry();
    runtime
        .lookup_assistant_segments(assistant_id)
        .expect("assistant entry")
        .text
        .extend_from_slice(b"streaming");

    assert_eq!((raw_id, user_id, assistant_id), (1, 2, 3));
    assert_eq!(runtime.next_entry_id(), 4);
    assert!(matches!(
        &runtime.entries()[2],
        TranscriptEntry::AssistantTurn { segments, .. } if segments.text == b"streaming"
    ));
}

#[test]
fn raw_transcript_entries_retain_their_explicit_or_default_class() {
    let mut runtime = TranscriptRuntime::default();

    let classified = runtime.append_raw_transcript_entry_classified(b"running\n", RawEntryClass::ToolStatus);
    let unclassified = runtime.append_raw_transcript_entry(b"raw entry\n");

    assert_eq!(runtime.raw_entry_class(classified), Some(RawEntryClass::ToolStatus));
    assert_eq!(runtime.raw_entry_class(unclassified), Some(RawEntryClass::UnknownRaw));
}

#[test]
fn raw_entry_updates_preserve_content_identity_and_class() {
    let mut runtime = TranscriptRuntime::default();
    let first = runtime.append_raw_transcript_entry_classified(b"first\n", RawEntryClass::ToolStatus);
    let second = runtime.append_raw_transcript_entry(b"second\n");

    assert!(runtime.update_raw_bytes_entry(first, b"first updated\n"));
    assert_eq!(runtime.raw_entry_class(first), Some(RawEntryClass::ToolStatus));
    assert!(matches!(
        &runtime.entries()[0],
        TranscriptEntry::RawBytes { id, bytes, .. }
            if *id == first && bytes == b"first updated\n"
    ));
    assert!(matches!(
        &runtime.entries()[1],
        TranscriptEntry::RawBytes { id, bytes, .. }
            if *id == second && bytes == b"second\n"
    ));
}

#[test]
fn raw_entry_updates_reject_unknown_and_non_raw_identities() {
    let mut runtime = TranscriptRuntime::default();
    let raw_id = runtime.append_raw_bytes_entry(b"existing\n");
    let user_id = runtime.append_user_turn_owned(UserTurn::new("hello"));

    assert!(!runtime.update_raw_bytes_entry(u32::MAX, b"nope\n"));
    assert!(!runtime.update_raw_bytes_entry(user_id, b"hijack\n"));
    assert!(matches!(
        &runtime.entries()[0],
        TranscriptEntry::RawBytes { id, bytes, .. }
            if *id == raw_id && bytes == b"existing\n"
    ));
}

#[test]
fn raw_entry_class_changes_only_for_a_matching_raw_entry() {
    let mut runtime = TranscriptRuntime::default();
    let raw_id = runtime.append_raw_transcript_entry(b"raw entry\n");
    let user_id = runtime.append_user_turn_owned(UserTurn::new("hello"));

    assert!(runtime.set_raw_entry_class(raw_id, RawEntryClass::SubagentStatus));
    assert_eq!(runtime.raw_entry_class(raw_id), Some(RawEntryClass::SubagentStatus));
    assert!(!runtime.set_raw_entry_class(user_id, RawEntryClass::ToolStatus));
    assert!(!runtime.set_raw_entry_class(u32::MAX, RawEntryClass::ToolStatus));
}

#[test]
fn assistant_stream_opens_then_extends_one_trailing_turn() {
    let mut runtime = TranscriptRuntime::default();

    let first_id = runtime.stream_assistant_chunk(b"alpha ");
    let second_id = runtime.stream_assistant_chunk(b"beta");

    assert_eq!(first_id, second_id);
    assert_eq!(runtime.entries().len(), 1);
    assert!(matches!(
        &runtime.entries()[0],
        TranscriptEntry::AssistantTurn { id, segments, .. }
            if *id == first_id && segments.text == b"alpha beta"
    ));
}

#[test]
fn a_user_turn_forces_the_next_assistant_chunk_into_a_new_turn() {
    let mut runtime = TranscriptRuntime::default();

    let first_id = runtime.stream_assistant_chunk(b"assistant A");
    let user_id = runtime.append_user_turn_owned(UserTurn::new("next user prompt"));
    let second_id = runtime.stream_assistant_chunk(b"assistant B");

    assert_ne!(first_id, second_id);
    assert_eq!((first_id, user_id, second_id), (1, 2, 3));
    assert!(matches!(
        &runtime.entries()[2],
        TranscriptEntry::AssistantTurn { segments, .. }
            if segments.text == b"assistant B"
    ));
}

#[test]
fn clearing_entries_does_not_reuse_their_identities() {
    let mut runtime = TranscriptRuntime::default();
    runtime.append_raw_bytes_entry(b"first");
    runtime.append_raw_bytes_entry(b"second");

    runtime.clear_transcript();

    assert!(runtime.entries().is_empty());
    assert_eq!(runtime.append_raw_bytes_entry(b"after-clear"), 3);
}

#[test]
fn semantic_notice_replacement_preserves_identity_and_timestamp() {
    let mut runtime = TranscriptRuntime::default();
    let entry_id =
        runtime.append_replaceable_semantic_notice(SemanticNotice::new("build", NoticeTone::Warning, "first body"));
    let created_at_ms = runtime.entries()[0].created_at_ms();

    assert!(
        runtime
            .replace_semantic_notice(
                entry_id,
                SemanticNotice::new("deploy", NoticeTone::Success, "replacement body with /tmp/output/path",)
                    .only_in_full(),
            )
            .expect("pinned replacement")
    );
    assert!(matches!(
        &runtime.entries()[0],
        TranscriptEntry::SemanticNotice {
            id,
            created_at_ms: retained_created_at_ms,
            inline_hidden: false,
            topic,
            tone: NoticeTone::Success,
            body,
            visibility: NoticeVisibility::FullOnly,
            pending_replacement: false,
        } if *id == entry_id
            && *retained_created_at_ms == created_at_ms
            && topic == "deploy"
            && body == "replacement body with /tmp/output/path"
    ));
    assert_eq!(
        runtime.replace_semantic_notice(
            entry_id,
            SemanticNotice::new("again", NoticeTone::Information, "must not apply"),
        ),
        Err(TranscriptRuntimeError::Store(
            TranscriptStoreError::MissingNoticeReplacementPin
        ))
    );
    assert!(
        !runtime
            .replace_semantic_notice(
                entry_id + 1,
                SemanticNotice::new("missing", NoticeTone::Information, "unchanged"),
            )
            .expect("a missing identity is not an error")
    );
}

#[test]
fn semantic_notice_is_shared_by_compact_and_full_public_projections() {
    let mut runtime = TranscriptRuntime::default();
    let entry_id = runtime.append_semantic_notice(SemanticNotice::new(
        "paths",
        NoticeTone::Information,
        "review /workspace/packages/terminal/rendering.zig before continuing",
    ));

    let compact = render_entries_to_bytes(runtime.entries(), 80, Styles::default());
    let full = runtime.build_full_transcript_projection(None).expect("full projection");

    assert!(compact.windows(5).any(|window| window == b"paths"));
    assert!(compact.windows(10).any(|window| window == b"/workspace"));
    assert_eq!(runtime.entries()[0].id(), entry_id);
    assert_ne!(full, Default::default());
}

#[test]
fn focused_source_tracks_one_entry_while_omitting_another() {
    let mut runtime = TranscriptRuntime::default();
    let focused = runtime.append_raw_bytes_entry(b"focused row\n");
    let omitted = runtime.append_raw_bytes_entry(b"omitted row\n");

    let source = runtime
        .prepare_transcript_source_for_frame_interruptible(
            Some(focused),
            Some(omitted),
            None::<&mut trogonai_harness_render::build_checkpoint::BuildCheckpoint<fn() -> bool>>,
        )
        .expect("source preparation");

    assert_eq!(source.tracked_entry_id, Some(focused));
    assert!(source.bytes.windows(11).any(|bytes| bytes == b"focused row"));
    assert!(!source.bytes.windows(11).any(|bytes| bytes == b"omitted row"));
}

#[test]
fn user_turn_skill_tokens_survive_retention_and_reflow_rendering() {
    let mut runtime = TranscriptRuntime::default();
    let text = "raw $review then $review";
    let token = SkillTokenSpan::new(
        Span::new("raw $review then ".len(), text.len()).expect("valid token span"),
        "review",
        "/tmp/review",
        None,
    );

    runtime.append_user_turn_owned_with_skill_tokens(UserTurn::new(text), &[token]);

    let TranscriptEntry::UserTurn { skill_tokens, .. } = &runtime.entries()[0] else {
        panic!("user entry")
    };
    assert_eq!(skill_tokens.len(), 1);
    assert_eq!(skill_tokens[0].name(), "review");
    let rendered = render_entries_to_bytes(runtime.entries(), 80, Styles::default());
    assert!(rendered.windows(12).any(|bytes| bytes == b"$review then"));
    assert!(rendered.windows(6).any(|bytes| bytes == b"review"));
}

#[test]
fn command_output_chunks_consolidate_without_losing_public_source_content() {
    let mut runtime = TranscriptRuntime::default();
    let styles = Styles::default();

    runtime
        .write_command_output_chunk(styles, Stream::Stdout, b"one\n", true)
        .expect("first chunk");
    runtime
        .write_command_output_chunk(styles, Stream::Stderr, b"two\n", true)
        .expect("second chunk");
    let before = runtime.prepare_transcript_source(None);

    runtime
        .flush_command_output_summary(styles, true)
        .expect("summary consolidation");
    let after = runtime.prepare_transcript_source(None);

    for expected in [b"one".as_slice(), b"two".as_slice()] {
        assert!(before.bytes.windows(expected.len()).any(|bytes| bytes == expected));
        assert!(after.bytes.windows(expected.len()).any(|bytes| bytes == expected));
    }
    assert!(
        runtime
            .entries()
            .iter()
            .all(|entry| runtime.raw_entry_class(entry.id()) == Some(RawEntryClass::CommandOutput))
    );
}

#[test]
fn command_output_completion_only_closes_the_matching_lifecycle() {
    let mut runtime = TranscriptRuntime::default();
    let styles = Styles::default();
    let active = lifecycle_id(81, "active-command");
    let other = lifecycle_id(82, "other-command");

    runtime
        .write_command_output_chunk_for_lifecycle(styles, Some(&active), Stream::Stdout, b"open\n", true)
        .expect("open command output");
    assert_eq!(runtime.open_command_output_lifecycle_id(), Some(&active));

    runtime
        .flush_command_output_summary_for_lifecycle(styles, Some(&other), true)
        .expect("mismatched completion is ignored");
    assert_eq!(runtime.open_command_output_lifecycle_id(), Some(&active));

    runtime
        .flush_command_output_summary_for_lifecycle(styles, Some(&active), true)
        .expect("matching completion");
    assert!(runtime.open_command_output_lifecycle_id().is_none());
}

#[test]
fn completed_tool_status_keeps_terminal_kind_and_summary() {
    let mut runtime = TranscriptRuntime::default();
    let entry_id =
        runtime.write_completed_tool_status_returning_entry_id(ToolOutcomeKind::Cancelled, b"Command cancelled", true);

    assert_eq!(runtime.raw_entry_class(entry_id), Some(RawEntryClass::ToolStatus));
    let label = runtime.tool_status_entry_label(entry_id).expect("tool status label");
    assert!(
        label
            .windows(b"Command cancelled".len())
            .any(|bytes| bytes == b"Command cancelled")
    );
    assert!(
        label
            .windows(b"What can trogonai do differently?".len())
            .any(|bytes| bytes == b"What can trogonai do differently?")
    );
}

#[test]
fn authoritative_lifecycle_reuses_the_provisional_entry_and_identity_group() {
    let mut runtime = TranscriptRuntime::default();
    let provisional = lifecycle_id(7, "provisional");
    let group = ToolPresentationGroupId::new(TurnId::new(7), StepId::new(11));
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::Provisional(ProvisionalTool {
            id: provisional.clone(),
            presentation_group: Some(group),
            tool_name: Some(tool_name("terminal")),
            activity_kind: ToolActivityKind::Command,
        }))
        .expect("provisional lifecycle");
    let provisional_entry = runtime
        .tool_activity_record(&provisional)
        .expect("provisional record")
        .entry;

    let authoritative = lifecycle_id(7, "authoritative");
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
            id: authoritative.clone(),
            presentation_group: Some(ToolPresentationGroupId::new(TurnId::new(7), StepId::new(12))),
            reconciles: Some(tool_call_id("provisional")),
            tool_name: tool_name("terminal"),
            activity_kind: ToolActivityKind::Command,
            arguments_json: Some(r#"{"command":"printf approved"}"#.to_owned()),
            place_after_current_transcript: false,
            resolved_display_target: None,
        }))
        .expect("authoritative lifecycle");

    assert!(runtime.tool_activity_record(&provisional).is_none());
    assert_eq!(
        runtime
            .tool_activity_record(&authoritative)
            .expect("authoritative record")
            .entry,
        provisional_entry
    );
    assert_eq!(runtime.lifecycle_pin_count(), 1);
}

#[test]
fn lifecycle_terminal_and_batch_cleanup_release_the_retained_pin() {
    let mut runtime = TranscriptRuntime::default();
    let id = lifecycle_id(12, "read");
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
            id: id.clone(),
            presentation_group: None,
            reconciles: None,
            tool_name: tool_name("read_file"),
            activity_kind: ToolActivityKind::Read,
            arguments_json: None,
            place_after_current_transcript: false,
            resolved_display_target: None,
        }))
        .expect("tool starts");
    let entry_id = runtime.tool_activity_record(&id).expect("active record").entry.get();

    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::Terminal(FinishedTool {
            id: id.clone(),
            outcome: ToolOutcome::new(ToolOutcomeKind::Completed, "Read file"),
            result: Some("contents".to_owned()),
            result_memory: None,
            command_artifact_handle: None,
        }))
        .expect("tool finishes");
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::TurnFinished(TurnFinished {
            turn: TurnId::new(12),
            outcome: TurnPresentationOutcome::Completed,
        }))
        .expect("turn finishes");

    assert!(runtime.is_lifecycle_pinned(entry_id));
    runtime.finish_lifecycle_batch().expect("batch cleanup");
    assert!(!runtime.is_lifecycle_pinned(entry_id));
    assert_eq!(runtime.tool_activity_record_count(), 0);
    assert_eq!(runtime.finalized_tool_turn_watermark(), TurnId::new(12));
}

#[test]
fn unknown_lifecycle_progress_is_rejected_without_creating_entries() {
    let mut runtime = TranscriptRuntime::default();

    assert_eq!(
        runtime.apply_tool_lifecycle(ToolLifecycleEvent::Progress {
            id: lifecycle_id(1, "missing"),
            text: "still running".to_owned(),
        }),
        Err(TranscriptRuntimeError::UnknownToolLifecycleIdentity)
    );
    assert!(runtime.entries().is_empty());
    assert_eq!(runtime.tool_activity_record_count(), 0);
}

#[test]
fn reserved_viewport_initialization_clamps_the_launch_owned_row() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(46, 131, 42, 43, 44, 45, 46),
        ..TranscriptRuntime::default()
    };

    runtime.init_viewport_with_reserved_rows(45, 11);

    assert_eq!(runtime.viewport.viewport_top_row, 32);
    assert_eq!(runtime.viewport.owned_top_row, 32);
    assert_eq!(runtime.viewport.cursor_row, 32);
    assert_eq!(runtime.viewport.min_visible_viewport_rows, 11);
}

#[test]
fn terminal_reset_drops_stale_footer_clear_before_reanchoring() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(36, 120, 32, 33, 34, 35, 36),
        ..TranscriptRuntime::default()
    };
    runtime.viewport.layout = runtime.layout;
    runtime.viewport.owned_top_row = 22;
    runtime.viewport.viewport_top_row = 22;
    runtime.viewport.reflow_clear_guard_rows = 3;
    runtime.viewport.viewport_clear_pending = true;
    runtime.viewport.min_visible_viewport_rows = 11;
    runtime.resize_history_row_delta = Some(4);
    runtime.render_requests.request_invalidation(FrameInvalidationRange {
        reason: FrameInvalidationReason::ExternalClear,
        top: 25,
        bottom: 36,
    });
    let mut footer_viewport = FooterViewport {
        has_frame: true,
        externally_invalidated: true,
        ..FooterViewport::default()
    };

    runtime.request_terminal_reset(&mut footer_viewport);

    assert_eq!(runtime.viewport.owned_top_row, 1);
    assert_eq!(runtime.viewport.viewport_top_row, 1);
    assert_eq!(runtime.viewport.reflow_clear_guard_rows, 0);
    assert!(!runtime.viewport.viewport_clear_pending);
    assert_eq!(runtime.viewport.min_visible_viewport_rows, 11);
    assert!(runtime.resize_history_row_delta.is_none());
    assert!(runtime.terminal_reset_pending);
    assert!(!footer_viewport.has_frame);
    assert!(!footer_viewport.externally_invalidated);
    assert_eq!(
        runtime.render_requests.pending_invalidations().ranges(),
        &[FrameInvalidationRange {
            reason: FrameInvalidationReason::ViewportReanchor,
            top: 1,
            bottom: 36,
        }]
    );
}

#[test]
fn resize_reset_reanchors_before_recording_the_history_delta() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(24, 80, 20, 21, 22, 23, 24),
        ..TranscriptRuntime::default()
    };
    runtime.viewport.layout = runtime.layout;
    runtime.viewport.min_visible_viewport_rows = 7;
    let mut footer_viewport = FooterViewport::default();

    runtime.request_terminal_reset_after_resize(&mut footer_viewport, Some(-3));

    assert_eq!(runtime.viewport.viewport_top_row, 1);
    assert_eq!(runtime.viewport.min_visible_viewport_rows, 7);
    assert_eq!(runtime.resize_history_row_delta, Some(-3));
    assert!(runtime.terminal_reset_pending);
}

#[test]
fn forgetting_shimmer_clears_runtime_and_paint_trace_state() {
    let mut runtime = TranscriptRuntime {
        shimmer_active: true,
        shimmer_is_overlay: true,
        paint_trace: trogonai_harness_render::transcript_painter::TranscriptPaintTrace {
            shimmer_row: Some(9),
            shimmer_over_footer: true,
            shimmer_label_hash: 42,
            ..Default::default()
        },
        ..TranscriptRuntime::default()
    };

    runtime.forget_shimmer();

    assert!(!runtime.shimmer_active);
    assert!(!runtime.shimmer_is_overlay);
    assert_eq!(runtime.paint_trace.shimmer_row, None);
    assert!(!runtime.paint_trace.shimmer_over_footer);
    assert_eq!(runtime.paint_trace.shimmer_label_hash, 0);
}

#[test]
fn transcript_byte_writer_does_not_create_a_raw_entry() {
    let mut runtime = TranscriptRuntime::default();

    runtime.write_transcript_bytes(b"structured writer bytes\n", true);

    assert!(runtime.entries().is_empty());
    assert_eq!(runtime.store.transcript, b"structured writer bytes\n");
    assert_eq!((runtime.store.cursor_row, runtime.store.cursor_col), (2, 1));
}

#[test]
fn unrecorded_raw_writes_advance_cursor_without_changing_retained_content() {
    let mut runtime = TranscriptRuntime::default();
    runtime.write_transcript(b"stable\n", true);
    let retained_entries = runtime.entries().len();
    let retained_bytes = runtime.store.transcript.clone();

    assert_eq!(runtime.write_transcript(b"transient\n", false), 0);

    assert_eq!(runtime.entries().len(), retained_entries);
    assert_eq!(runtime.store.transcript, retained_bytes);
    assert_eq!((runtime.store.cursor_row, runtime.store.cursor_col), (3, 1));
}

#[test]
fn replaceable_updates_keep_one_classified_entry_and_identity() {
    let mut runtime = TranscriptRuntime::default();
    runtime.write_transcript(b"started\n", true);
    let entry_id = runtime.append_replaceable_transcript_line_classified(
        b"\x1b[38;5;245mprogress one\n\x1b[0m",
        RawEntryClass::SubagentStatus,
    );

    assert!(runtime.replace_trailing_transcript_line(b"\x1b[38;5;245mprogress two\n\x1b[0m"));

    assert_eq!(runtime.entries().len(), 2);
    assert_eq!(runtime.raw_entry_class(entry_id), Some(RawEntryClass::SubagentStatus));
    assert!(matches!(
        &runtime.entries()[1],
        TranscriptEntry::RawBytes { id, bytes, .. }
            if *id == entry_id && bytes == b"\x1b[38;5;245mprogress two\n\x1b[0m"
    ));
    assert_eq!(
        runtime.store.transcript,
        b"started\n\x1b[38;5;245mprogress two\n\x1b[0m"
    );
}

#[test]
fn cursor_recomputation_uses_resized_width_and_skips_ansi() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(24, 6, 20, 21, 22, 23, 24),
        ..TranscriptRuntime::default()
    };
    runtime.store.transcript = b"\x1b[38;5;245mhello world\nabc\x1b[0m".to_vec();
    runtime.store.cursor_row = 99;
    runtime.store.cursor_col = 99;

    runtime.recompute_cursor_from_transcript();

    assert_eq!((runtime.store.cursor_row, runtime.store.cursor_col), (3, 4));
    runtime.reset_cursor_tracking();
    assert_eq!((runtime.store.cursor_row, runtime.store.cursor_col), (1, 1));
}

#[test]
fn reconstructive_paint_rebuilds_cache_and_requests_diagnostic_wipe() {
    let mut runtime = TranscriptRuntime::default();
    runtime.append_raw_transcript_entry_classified(b"recorded reconstruction\n", RawEntryClass::SubagentStatus);
    runtime.store.transcript = b"poisoned cache\n".to_vec();

    runtime.reconstructive_paint();

    assert!(runtime.store.transcript.windows(8).any(|part| part == b"recorded"));
    assert!(!runtime.store.transcript.windows(8).any(|part| part == b"poisoned"));
    assert!(runtime.viewport.viewport_clear_pending);
    assert_eq!(
        runtime.frame_invalidations.ranges(),
        &[FrameInvalidationRange {
            reason: FrameInvalidationReason::DiagnosticWipe,
            top: 1,
            bottom: 24,
        }]
    );
}

#[test]
fn visible_snapshot_preserves_styles_geometry_and_footer_gap() {
    let mut runtime = TranscriptRuntime {
        has_painted_transcript: true,
        committed_frame_layout: CommittedLayoutSnapshot {
            footer_area: FrameRect { top: 5, bottom: 6 },
            ..CommittedLayoutSnapshot::default()
        },
        ..TranscriptRuntime::default()
    };
    runtime.viewport.last_visible_transcript_top_row = 2;
    runtime.viewport.last_visible_transcript_last_row = 3;
    let mut shadow = Grid::new(12, 6).expect("valid grid");
    shadow
        .feed(
            b"\x1b[1;1Hnot cached\x1b[2;1H\
              \x1b]8;;https://example.com\x1b\\\
              \x1b[1;3;38;2;1;2;3m\x1b[48;5;245mvisible one\x1b[0m\
              \x1b]8;;\x1b\\\x1b[3;1H\x1b[31mvisible two\x1b[0m",
        )
        .expect("feed snapshot");

    let snapshot = runtime
        .snapshot_visible_transcript_text(Some(&shadow), 128)
        .expect("visible snapshot");

    assert_eq!((snapshot.terminal_rows, snapshot.terminal_cols), (6, 12));
    assert!(snapshot.complete);
    assert_eq!(
        snapshot.text,
        b"\x1b[0m\x1b[1m\x1b[3m\x1b[38;2;1;2;3m\
          \x1b[48;5;245mvisible one\x1b[0m\n\
          \x1b[0m\x1b[31mvisible two\x1b[0m\n\n"
    );
}

#[test]
fn visible_snapshot_omits_the_leading_welcome_block() {
    let mut runtime = TranscriptRuntime {
        has_painted_transcript: true,
        ..TranscriptRuntime::default()
    };
    runtime.append_raw_bytes_entry_classified(b"trogonai-agent - Run /help for commands\n\n", RawEntryClass::Welcome);
    runtime.viewport.last_visible_transcript_top_row = 1;
    runtime.viewport.last_visible_transcript_last_row = 4;
    runtime.viewport.last_viewport_selection = Some(ViewportSelection {
        top_row: 1,
        bottom_row: 4,
        start_line: 0,
        partial_skip_rows: 0,
        line_count: 4,
        last_visible_row: 4,
        last_visible_row_blank: false,
        tail_kind: None,
        replaceable_start_row: 4,
        split_active: false,
        split_prefix_lines: 0,
        split_suffix_start_line: 0,
    });
    let mut shadow = Grid::new(40, 6).expect("valid grid");
    shadow
        .feed(
            b"\x1b[1;1Htrogonai - Run /help for commands\
              \x1b[3;1Hvisible one\x1b[4;1Hvisible two",
        )
        .expect("feed snapshot");

    let snapshot = runtime
        .snapshot_visible_transcript_text(Some(&shadow), 128)
        .expect("visible snapshot");

    assert!(snapshot.complete);
    assert_eq!(snapshot.text, b"visible one\nvisible two\n");
}

#[test]
fn visible_snapshot_keeps_complete_utf8_tail_rows_within_the_byte_limit() {
    let mut runtime = TranscriptRuntime {
        has_painted_transcript: true,
        ..TranscriptRuntime::default()
    };
    runtime.viewport.last_visible_transcript_top_row = 1;
    runtime.viewport.last_visible_transcript_last_row = 3;
    let mut shadow = Grid::new(12, 6).expect("valid grid");
    shadow
        .feed("\x1b[1;1Holdest\x1b[2;1H\u{f8}\u{f8}\x1b[3;1HTAIL".as_bytes())
        .expect("feed snapshot");

    let snapshot = runtime
        .snapshot_visible_transcript_text(Some(&shadow), 10)
        .expect("visible snapshot");

    assert!(!snapshot.complete);
    assert_eq!(snapshot.text, "\u{f8}\u{f8}\nTAIL\n".as_bytes());
    assert!(std::str::from_utf8(&snapshot.text).is_ok());
}

#[test]
fn visible_snapshot_requires_a_shadow_a_paint_and_nonempty_rows() {
    let mut runtime = TranscriptRuntime::default();
    let shadow = Grid::new(12, 6).expect("valid grid");
    assert!(runtime.snapshot_visible_transcript_text(Some(&shadow), 128).is_none());

    runtime.has_painted_transcript = true;
    runtime.viewport.last_visible_transcript_top_row = 1;
    runtime.viewport.last_visible_transcript_last_row = 2;
    assert!(runtime.snapshot_visible_transcript_text(None, 128).is_none());
    assert!(runtime.snapshot_visible_transcript_text(Some(&shadow), 128).is_none());
}

#[test]
fn visual_epoch_replaces_ordinary_entries_and_preserves_live_tool_identity() {
    let mut runtime = TranscriptRuntime::default();
    runtime.append_raw_transcript_entry_classified(b"old transcript\n", RawEntryClass::SubagentStatus);
    let id = lifecycle_id(7, "call-7");
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
            id: id.clone(),
            presentation_group: None,
            reconciles: None,
            tool_name: tool_name("read_file"),
            activity_kind: ToolActivityKind::Read,
            arguments_json: None,
            place_after_current_transcript: false,
            resolved_display_target: None,
        }))
        .expect("tool starts");
    let entry_id = runtime.tool_activity_record(&id).expect("live tool").entry.get();
    runtime.has_painted_transcript = true;
    runtime.viewport.pending_scroll_compact = true;

    runtime.reset_visual_epoch(b"welcome\n");

    assert!(runtime.store.transcript.starts_with(b"welcome\n"));
    assert!(
        !runtime
            .store
            .transcript
            .windows(b"old transcript".len())
            .any(|bytes| bytes == b"old transcript")
    );
    assert_eq!(
        runtime
            .tool_activity_record(&id)
            .expect("preserved live tool")
            .entry
            .get(),
        entry_id
    );
    assert!(runtime.is_lifecycle_pinned(entry_id));
    assert!(!runtime.has_painted_transcript);
    assert!(!runtime.viewport.pending_scroll_compact);
    assert!(runtime.viewport.last_viewport_selection.is_none());
    assert!(matches!(
        runtime.transcript_commit_state,
        trogonai_harness_render::transcript_runtime::TranscriptCommitState::Invalid
    ));

    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::Progress {
            id,
            text: "still running".to_owned(),
        })
        .expect("live identity accepts progress");
    assert!(
        runtime
            .store
            .transcript
            .windows(b"still running".len())
            .any(|bytes| bytes == b"still running")
    );
}

#[test]
fn structured_source_keeps_tracked_entries_before_the_cache_tail() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(10, 40, 6, 7, 8, 9, 10),
        store: TranscriptStore::new("tracked".len() + 1, usize::MAX),
        ..TranscriptRuntime::default()
    };
    let removed_id = runtime.append_raw_transcript_entry_classified(b"removed\n", RawEntryClass::CommandOutput);
    let retained_id = runtime.append_raw_transcript_entry_classified(b"tracked\n", RawEntryClass::CommandOutput);

    let retained = runtime.prepare_transcript_source(Some(retained_id));
    assert_eq!(retained.bytes, b"removed\ntracked");
    assert_eq!(retained.tracked_entry_start_line, Some(1));

    let removed = runtime.prepare_transcript_source(Some(removed_id));
    assert_eq!(removed.bytes, b"removed\ntracked");
    assert_eq!(removed.tracked_entry_start_line, Some(0));

    runtime.store.max_transcript_bytes = 4;
    let partial = runtime.prepare_transcript_source(Some(retained_id));
    assert_eq!(partial.bytes, b"removed\ntracked");
    assert_eq!(partial.tracked_entry_start_line, Some(1));
}

#[test]
fn structured_source_keeps_the_welcome_boundary_before_the_cache_tail() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(10, 40, 6, 7, 8, 9, 10),
        ..TranscriptRuntime::default()
    };
    runtime.append_raw_bytes_entry_classified(b"welcome one\nwelcome two\n", RawEntryClass::Welcome);
    runtime.append_raw_bytes_entry_classified(b"tail\n", RawEntryClass::SubagentStatus);

    let uncapped = runtime.prepare_transcript_source(None);
    let boundary = uncapped.welcome_boundary.expect("welcome boundary");
    assert_eq!((boundary.full_cut_line, boundary.tail_replay_line), (3, 1));
    assert_eq!(uncapped.welcome_cut_line, Some(3));

    runtime.store.max_transcript_bytes = "tail".len() + 1;
    let capped = runtime.prepare_transcript_source(None);
    assert_eq!(capped.bytes, b"welcome one\nwelcome two\n\ntail");
    assert_eq!(capped.welcome_boundary, Some(boundary));
    assert_eq!(capped.welcome_cut_line, Some(3));
}

#[test]
fn structured_source_derives_the_replaceable_span_from_full_bytes() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(8, 20, 5, 6, 7, 8, 8),
        store: TranscriptStore::new(4, usize::MAX),
        ..TranscriptRuntime::default()
    };
    runtime.append_raw_transcript_entry_classified(b"prefix\n", RawEntryClass::CommandOutput);
    runtime.append_replaceable_transcript_line_classified(b"0123456789", RawEntryClass::CommandOutput);

    let source = runtime.prepare_transcript_source(None);
    assert_eq!(source.bytes, b"prefix\n0123456789");
    assert!(source.replaceable_last_line);
    assert_eq!(source.replaceable_start, "prefix\n".len());
    assert!(source.preview.replaceable_active);
    assert_eq!(source.preview.natural_visual_rows, 2);
    assert_eq!(source.preview.tail_kind, Some(TranscriptBlockKind::CommandOutput));
}

#[test]
fn structured_source_preview_matches_full_paint_geometry() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(8, 4, 5, 6, 7, 8, 8),
        ..TranscriptRuntime::default()
    };
    runtime.append_raw_transcript_entry_classified(b"removed-long\n", RawEntryClass::CommandOutput);
    runtime.append_raw_transcript_entry_classified(b"tail\n\n", RawEntryClass::ToolStatus);
    runtime.store.max_transcript_bytes = "tail".len() + 1;

    let source = runtime.prepare_transcript_source(None);
    assert_eq!(source.bytes, b"removed-long\n\ntail");
    assert_eq!(source.preview.natural_visual_rows, 5);
    assert!(source.preview.trailing_boundary_blank_rows >= 1);
    assert!(source.preview.footer_boundary_gap_rows >= 1);
    assert_eq!(source.preview.tail_kind, Some(TranscriptBlockKind::ToolStatus));

    let prepared =
        runtime.prepare_transcript_surface_paint_from_source_for_area(&source, FrameRect { top: 1, bottom: 5 });
    assert!(prepared.total_lines >= 1);
    assert!(!prepared.source_visual_rows().is_empty());
}

#[test]
fn hidden_context_notices_do_not_change_compact_tail_policy() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(12, 80, 8, 9, 10, 11, 12),
        ..TranscriptRuntime::default()
    };
    runtime.stream_assistant_chunk(b"visible response");
    runtime.append_semantic_notice(
        SemanticNotice::new("context", NoticeTone::Warning, "hidden trailing context").only_in_full(),
    );
    runtime.viewport.last_paint_bottom_reserved_rows = 2;

    let source = runtime.prepare_transcript_source(None);
    assert!(!source.bytes.windows(7).any(|bytes| bytes == b"hidden "));
    assert_eq!(source.preview.tail_kind, Some(TranscriptBlockKind::AssistantTurn));
    assert_eq!(source.preview.footer_boundary_gap_rows, 1);
    assert_eq!(runtime.transient_assistant_gap_rows(), 1);
    assert_eq!(runtime.preserved_bottom_reservation_rows(), 2);

    let mut only_context = TranscriptRuntime {
        layout: runtime.layout,
        ..TranscriptRuntime::default()
    };
    only_context.append_semantic_notice(
        SemanticNotice::new("context", NoticeTone::Warning, "only hidden context").only_in_full(),
    );
    only_context.viewport.last_paint_bottom_reserved_rows = 2;
    let empty = only_context.prepare_transcript_source(None);
    assert!(empty.bytes.is_empty());
    assert_eq!(empty.preview.tail_kind, None);
    assert_eq!(only_context.preserved_bottom_reservation_rows(), 0);
}

#[test]
fn recorded_projection_ignores_a_poisoned_cache_without_rebuilding_it() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(12, 40, 8, 9, 10, 11, 12),
        ..TranscriptRuntime::default()
    };
    runtime.append_raw_transcript_entry_classified(b"recorded first\n", RawEntryClass::SubagentStatus);
    let tracked_id = runtime.append_raw_transcript_entry_classified(b"recorded tracked\n", RawEntryClass::ToolStatus);
    runtime.store.transcript = b"poisoned cache\n".to_vec();
    runtime.store.transcript_cache_origin_untrimmed = false;
    runtime.store.pending_resume_source = None;

    assert_eq!(runtime.preview_transcript_flow().natural_visual_rows, 3);
    let prepared = runtime
        .prepare_transcript_surface_paint_for_area_tracking_entry(FrameRect { top: 1, bottom: 4 }, Some(tracked_id));
    assert!(prepared.bytes.windows(14).any(|bytes| bytes == b"recorded first"));
    assert!(prepared.bytes.windows(16).any(|bytes| bytes == b"recorded tracked"));
    assert!(!prepared.bytes.windows(8).any(|bytes| bytes == b"poisoned"));
    assert_eq!(prepared.tracked_entry_row, Some(3));
    assert_eq!(runtime.store.transcript, b"poisoned cache\n");
}

#[test]
fn cache_only_paint_excludes_unrecorded_transient_bytes() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(10, 40, 6, 7, 8, 9, 10),
        ..TranscriptRuntime::default()
    };
    runtime.store.transcript = b"cache only\n".to_vec();
    runtime.write_transcript(b"transient only\n", false);

    assert!(runtime.entries().is_empty());
    assert_eq!(runtime.store.transcript, b"cache only\n");
    assert_eq!(runtime.preview_transcript_flow().natural_visual_rows, 1);
    let prepared = runtime.prepare_transcript_surface_paint_for_area(FrameRect { top: 1, bottom: 3 });
    assert_eq!(prepared.bytes, b"cache only\n");
}

#[test]
fn zero_column_preparation_uses_cache_fallback_even_with_entries() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(10, 40, 6, 7, 8, 9, 10),
        ..TranscriptRuntime::default()
    };
    runtime.append_raw_transcript_entry_classified(b"recorded source\n", RawEntryClass::SubagentStatus);
    runtime.store.transcript = b"bootstrap cache\n".to_vec();
    runtime.store.pending_resume_source = None;
    runtime.layout = Layout::from_geometry(10, 0, 6, 7, 8, 9, 10);

    assert_eq!(runtime.prepare_transcript_source(None).bytes, b"bootstrap cache\n");
}

fn lifecycle_id(turn: u64, call: &str) -> ToolLifecycleId {
    ToolLifecycleId::new(TurnId::new(turn), tool_call_id(call))
}

fn tool_call_id(value: &str) -> ToolCallId {
    ToolCallId::new(value).expect("valid test call identity")
}

fn tool_name(value: &str) -> ToolName {
    ToolName::new(value).expect("valid test tool name")
}
