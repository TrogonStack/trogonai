use crate::transcript_blocks::{CommandOutputStream, LineProvenance, ProjectionPart, TranscriptEntryClass};
use std::cell::Cell;
use std::future::Future;
use std::task::{Context, Poll, Waker};

use trogonai_harness_host::terminal_output::{
    CapturingTerminalOutput, TerminalFrameWriteError, TerminalOutput, TerminalOutputError,
};
use trogonai_harness_output::Candidates;
use trogonai_harness_types::{
    NoticeTone, NoticeVisibility, StepId, TokenCount, ToolCallId, ToolOutcome, ToolResultMemory, TurnTokens, UserTurn,
};

use super::*;
use crate::footer_layout::FooterRows;
use crate::frame_layout::TranscriptFlowPreview;
use crate::frame_scroll_plan;
use crate::paint_plan::{CellOwner, FooterReservationSource, FrameBand, FrameCursorTarget, FrameInvalidationReason};
use crate::source_preparation::prepare_retention_source;
use crate::terminal_diff::FrameScrollAttribution;
use crate::transcript_measure::visual_rows_for_line;
use crate::transcript_painter::{MeasuredHistoryEndpoint, MeasuredResizeTargetProvenance, ViewportCursor};
use crate::viewport_selection::{LineRef, TranscriptRef};

fn empty_styles() -> Styles<'static> {
    Styles::default()
}

fn stable_anchor(flow: &[u8], layout_id: u64) -> CommittedTranscriptAnchor {
    CommittedTranscriptAnchor {
        selection: test_selection(0),
        visual_offset: 0,
        history_visual_offset: 0,
        total_visual_rows: 1,
        flow: flow.to_vec(),
        flow_materialized: true,
        cursor_row: 1,
        cursor_col: 1,
        occupied_last_row: 1,
        occupied_last_row_blank: false,
        layout_id,
        measured_history_origin: None,
        row_provenance: Vec::new(),
        normal_buffer_recovery_pending: false,
        history_catchup_pending: false,
    }
}

fn recovery_receipt(flow: &[u8], resize_rows: u16, semantic_rows: u32) -> TranscriptRecoveryReceipt {
    TranscriptRecoveryReceipt {
        accepted_visual_offset: 0,
        accepted_history_visual_offset: 0,
        attempt_visual_offset: 0,
        attempt_total_visual_rows: 2,
        materialized_visual_offset: 0,
        materialized_visual_rows: 2,
        materialized_flow_len: Some(flow.len()),
        remaining_resize_reflow_rows: resize_rows,
        remaining_semantic_rows: semantic_rows,
        remaining_semantic_progress_rows: semantic_rows,
        remaining_unplanned_scroll_rows: 0,
        attempt_cols: 20,
        attempt_resize_history_row_delta: None,
        attempt_resize_history_committed: true,
        projection_rebase_pending: false,
        tracks_semantic_progress: true,
        flow: flow.to_vec(),
        flow_owned: true,
        presentation_resume_bytes: Vec::new(),
        presentation_pending_wrap: false,
        presentation_valid: false,
        cursor_row: 2,
        cursor_col: 1,
        document_append_committed: false,
        measured_history_origin: None,
        row_provenance: Vec::new(),
        normal_buffer_recovery_pending: false,
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let mut context = Context::from_waker(Waker::noop());
    let mut future = std::pin::pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}

#[test]
fn committed_row_provenance_tracks_stable_and_recovering_commits() {
    let provenance = RowProvenance {
        row: 3,
        source: LineProvenance::Entry {
            entry_id: 7,
            entry_class: TranscriptEntryClass::UnknownRaw,
            projection_part: ProjectionPart::Body,
        },
    };
    let mut runtime = TranscriptRuntime {
        transcript_commit_state: TranscriptCommitState::Stable(CommittedTranscriptAnchor {
            selection: test_selection(0),
            visual_offset: 0,
            history_visual_offset: 0,
            total_visual_rows: 1,
            flow: Vec::new(),
            flow_materialized: true,
            cursor_row: 1,
            cursor_col: 1,
            occupied_last_row: 1,
            occupied_last_row_blank: false,
            layout_id: 1,
            measured_history_origin: None,
            row_provenance: vec![provenance],
            normal_buffer_recovery_pending: false,
            history_catchup_pending: false,
        }),
        ..TranscriptRuntime::default()
    };
    assert_eq!(runtime.committed_row_provenance(), &[provenance]);

    runtime.transcript_commit_state = TranscriptCommitState::Recovering(TranscriptRecoveryReceipt {
        accepted_visual_offset: 0,
        accepted_history_visual_offset: 0,
        attempt_visual_offset: 0,
        attempt_total_visual_rows: 1,
        materialized_visual_offset: 0,
        materialized_visual_rows: 0,
        materialized_flow_len: None,
        remaining_resize_reflow_rows: 0,
        remaining_semantic_rows: 0,
        remaining_semantic_progress_rows: 0,
        remaining_unplanned_scroll_rows: 0,
        attempt_cols: 80,
        attempt_resize_history_row_delta: None,
        attempt_resize_history_committed: false,
        projection_rebase_pending: false,
        tracks_semantic_progress: false,
        flow: Vec::new(),
        flow_owned: true,
        presentation_resume_bytes: Vec::new(),
        presentation_pending_wrap: false,
        presentation_valid: false,
        cursor_row: 1,
        cursor_col: 1,
        document_append_committed: false,
        measured_history_origin: None,
        row_provenance: vec![provenance],
        normal_buffer_recovery_pending: false,
    });
    assert_eq!(runtime.committed_row_provenance(), &[provenance]);

    runtime.transcript_commit_state = TranscriptCommitState::Invalid;
    assert!(runtime.committed_row_provenance().is_empty());
}

#[test]
fn paint_guards_cover_explicit_and_painter_observation_windows() {
    let mut runtime = TranscriptRuntime::default();
    runtime.store.transcript.extend_from_slice(b"paint");

    let entry_len = runtime.begin_paint();
    assert_eq!(entry_len, 5);
    assert_eq!(
        runtime.assert_can_mutate_transcript(),
        Err(TranscriptRuntimeError::PaintGuardViolated)
    );
    runtime.end_paint(entry_len);
    assert!(runtime.assert_can_mutate_transcript().is_ok());

    runtime.begin_paint_silent();
    assert!(runtime.painting);
    runtime.end_paint_silent();
    assert!(!runtime.painting);

    let entry_len = TranscriptPaintHost::begin_paint(&mut runtime);
    assert!(runtime.painting);
    TranscriptPaintHost::end_paint(&mut runtime, entry_len);
    assert!(!runtime.painting);
}

#[test]
fn backing_store_delegation_preserves_cache_and_retention_contracts() {
    let mut runtime = TranscriptRuntime::default();
    runtime.store.max_transcript_bytes = 8;
    runtime.init_backing();
    assert!(runtime.store.transcript.capacity() >= 8);
    runtime.ensure_paint_reservation();

    runtime.rebuild_transcript_from_rendered(b"0123456789");
    assert_eq!(runtime.store.transcript, b"23456789");
    assert!(!runtime.store.transcript_cache_origin_untrimmed);

    let replaceable = runtime.append_replaceable_transcript_line_silent(b"tail\n");
    assert_eq!(runtime.replaceable_entry_id(), Some(replaceable));

    runtime.store.transcript.clear();
    runtime.rebuild_transcript_cache_from_entries();
    assert!(!runtime.store.transcript.is_empty());
    assert_eq!(
        runtime.store.reconciliation,
        Some((TranscriptSourceRewriteMode::Strict, "structured_rewrite"))
    );

    runtime.rebuild_transcript_cache_after_structured_rewrite();
    assert_eq!(
        runtime.store.reconciliation,
        Some((TranscriptSourceRewriteMode::PreserveSameEpoch, "structured_rewrite"))
    );

    runtime.refresh_folded_command_summary_indices();
    runtime.reconcile_detached_install_source(b"complete detached flow");
    assert_eq!(
        runtime.store.reconciliation,
        Some((TranscriptSourceRewriteMode::Strict, "resume_projection_install"))
    );

    runtime.store.max_retained_transcript_bytes = 1;
    assert!(runtime.enforce_structured_retention_and_report(None));
    assert!(runtime.store.retained_structured_bytes() <= 1);
    runtime.enforce_structured_retention(None);
}

#[test]
fn cached_compact_source_refreshes_after_streamed_assistant_text() {
    let mut runtime = TranscriptRuntime::default();
    runtime.append_raw_transcript_entry_classified(b"existing transcript\n", RawEntryClass::UnknownRaw);

    let before = runtime.cached_transcript_source();
    assert!(!before.bytes.windows(18).any(|value| value == b"streamed assistant"));

    runtime.stream_assistant_chunk(b"streamed assistant\n");
    let after = runtime.cached_transcript_source();

    assert!(after.bytes.windows(18).any(|value| value == b"streamed assistant"));
}

#[test]
fn cached_sources_observe_a_changed_command_output_style() {
    let first_style = Styles {
        dim_style: b"\x1b[2m",
        reset_style: b"\x1b[0m",
        ..Styles::default()
    };
    let next_style = Styles {
        dim_style: b"\x1b[31m",
        ..first_style
    };
    let mut runtime = TranscriptRuntime::default();
    runtime
        .write_command_output_chunk(first_style, Stream::Stdout, b"visible output\n", true)
        .expect("command output is retained");
    runtime
        .flush_command_output_summary(first_style, true)
        .expect("command output seals");
    let before = runtime.cached_transcript_source();

    runtime.set_command_output_render_policy(next_style);
    let fresh = runtime.prepare_transcript_source(None);
    assert_ne!(fresh.bytes, before.bytes, "the style change must affect the fixture");
    let cached = runtime.cached_transcript_source();
    assert_eq!(cached.bytes, fresh.bytes);
    assert_eq!(cached.line_provenance, fresh.line_provenance);
}

fn assert_cached_source_matches_fresh(runtime: &mut TranscriptRuntime) {
    let fresh = runtime.prepare_transcript_source(None);
    let cached = runtime.cached_transcript_source();
    assert_eq!(cached.bytes, fresh.bytes);
    assert_eq!(cached.line_provenance, fresh.line_provenance);
    assert_eq!(cached.columns, fresh.columns);
    assert_eq!(cached.welcome_cut_line, fresh.welcome_cut_line);
    assert_eq!(cached.cache_origin_untrimmed, fresh.cache_origin_untrimmed);
    assert_eq!(
        cached.recorded_entries_authoritative,
        fresh.recorded_entries_authoritative
    );
    assert_eq!(cached.publication_entries, fresh.publication_entries);
    assert_eq!(cached.publication_owned_end, fresh.publication_owned_end);
}

#[test]
fn cached_source_keys_preserve_geometry_presentation_and_first_commit_metadata() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(80, 24, 20),
        ..TranscriptRuntime::default()
    };
    runtime.write_transcript_classified(b"Welcome to the fixture\n", true, RawEntryClass::Welcome);
    runtime.append_raw_transcript_entry(b"A retained row with enough text to wrap when the terminal narrows.\n");
    let group = ToolPresentationGroupId::new(TurnId::new(1), StepId::new(1));
    apply_completed_read_for_finality_test(&mut runtime, 1, "first", Some(group));
    apply_completed_read_for_finality_test(&mut runtime, 1, "second", Some(group));
    assert_cached_source_matches_fresh(&mut runtime);
    runtime.layout = transcript_test_layout(24, 24, 20);
    assert_cached_source_matches_fresh(&mut runtime);
    runtime.layout = transcript_test_layout(80, 24, 20);
    runtime.store.presentation_mode = PresentationMode::Minimal;
    assert_cached_source_matches_fresh(&mut runtime);
    runtime.store.collapse_tool_calls = true;
    assert_cached_source_matches_fresh(&mut runtime);
    runtime.store.collapse_tool_calls = false;
    assert_cached_source_matches_fresh(&mut runtime);
    runtime.has_committed_frame = true;
    assert_cached_source_matches_fresh(&mut runtime);
    assert!(runtime.cached_transcript_source().welcome_cut_line.is_none());
}

#[test]
fn cached_source_tracks_committed_publication_ownership_and_full_mode() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(40, 12, 8),
        has_committed_frame: true,
        ..TranscriptRuntime::default()
    };
    let id = runtime.append_raw_transcript_entry(b"retained publication row\n");
    let source = runtime.cached_transcript_source();
    assert!(source.publication_entries.is_empty());
    let revision = runtime.full_transcript_content_revision;
    install_stable_anchor_for_test(&mut runtime, &source.bytes, test_selection(0), 0, 1, 1, 1);
    let mut identity = RetentionIdentity::capture(&runtime, &source);
    identity.publication_entries = vec![id];
    runtime.committed_retention_identity = identity;
    assert_eq!(runtime.full_transcript_content_revision, revision);
    assert_eq!(runtime.prepare_transcript_source(None).publication_entries, vec![id]);
    assert_cached_source_matches_fresh(&mut runtime);

    assert!(runtime.set_transcript_presentation_depth(TranscriptDepth::Full));
    assert_eq!(runtime.full_transcript_content_revision, revision);
    assert_cached_source_matches_fresh(&mut runtime);
    assert!(runtime.set_transcript_presentation_depth(TranscriptDepth::Inline));
    assert_eq!(runtime.full_transcript_content_revision, revision);
    assert_cached_source_matches_fresh(&mut runtime);
}

#[test]
fn unchanged_command_output_style_keeps_the_cached_source_revision() {
    let mut runtime = TranscriptRuntime::default();
    runtime.append_raw_transcript_entry(b"same style row\n");
    let source = runtime.cached_transcript_source();
    let revision = runtime.full_transcript_content_revision;
    let cache_entries = runtime.compact_transcript_source_cache.entries.iter().flatten().count();
    let styles = runtime.store.command.command_output_render.styles;
    runtime.set_command_output_render_policy(styles);
    assert_eq!(runtime.full_transcript_content_revision, revision);
    assert_eq!(runtime.cached_transcript_source().bytes, source.bytes);
    assert_eq!(
        runtime.compact_transcript_source_cache.entries.iter().flatten().count(),
        cache_entries
    );
}

#[test]
fn cached_compact_source_preserves_pending_resume_flow() {
    let mut runtime = TranscriptRuntime::default();
    runtime.append_raw_bytes_entry(b"retained tail only\n");
    runtime.store.pending_resume_source = Some(prepare_full_transcript_viewport_source(
        &runtime,
        b"full resume history\nretained tail only\n".to_vec(),
    ));

    let source = runtime.cached_transcript_source();

    assert!(source.bytes.windows(19).any(|value| value == b"full resume history"));
    assert!(
        runtime
            .compact_transcript_source_cache
            .entries
            .iter()
            .all(Option::is_none),
        "pending resume flow bypasses the ordinary compact cache"
    );
}

#[test]
fn committed_resume_publication_releases_the_frozen_source_before_live_output() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(40, 20, 4),
        ..TranscriptRuntime::default()
    };
    runtime.append_raw_transcript_entry(b"saved conversation\n");
    runtime.store.pending_resume_source = Some(prepare_full_transcript_viewport_source(
        &runtime,
        b"saved conversation\n".to_vec(),
    ));
    let source = runtime.prepare_transcript_source(None);
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);

    commit_prepared_partially_for_test(&mut runtime, &source, &mut prepared)
        .expect("partial resume publication resolves");
    assert!(runtime.store.pending_resume_source.is_some());
    assert_eq!(runtime.pending_resume_flow(), b"saved conversation\n");

    let source = runtime.prepare_transcript_source(None);
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    commit_prepared_for_test(&mut runtime, &source, &mut prepared).expect("complete resume publication resolves");
    assert_eq!(
        runtime.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Invalid
    );
    assert!(runtime.store.pending_resume_source.is_none());
    runtime.stream_assistant_chunk(b"next live answer\n");
    let live = runtime.prepare_transcript_source(None);
    assert!(live.bytes.windows(16).any(|bytes| bytes == b"next live answer"));
}

#[test]
fn interrupted_compact_source_build_does_not_publish_a_cache_entry() {
    let mut runtime = TranscriptRuntime::default();
    runtime.append_raw_bytes_entry(&b"transcript row\n".repeat(5000));
    let mut checkpoint = BuildCheckpoint::init(|| true);

    assert!(matches!(
        runtime.cached_transcript_source_interruptible(Some(&mut checkpoint)),
        Err(BuildCheckpointError::InputPending)
    ));
    assert!(
        runtime
            .compact_transcript_source_cache
            .entries
            .iter()
            .all(Option::is_none)
    );
}

#[test]
fn user_prompt_card_hands_reconciled_source_to_its_next_frame() {
    let mut runtime = TranscriptRuntime::default();
    runtime.append_raw_transcript_entry(&b"retained prefix row\n".repeat(5000));
    let _ = runtime.cached_transcript_source();
    runtime
        .write_user_prompt_card(UserTurn::new("next ordinary turn"), true, &[])
        .expect("the user card is retained");

    let revision = runtime.full_transcript_content_revision;
    let columns = runtime.layout.cols();
    let presentation_mode = runtime.store.presentation_mode;
    let collapse_tool_calls = runtime.store.collapse_tool_calls;
    let has_committed_frame = runtime.has_committed_frame;
    let handed_off = runtime
        .compact_transcript_source_cache
        .find(
            revision,
            columns,
            presentation_mode,
            collapse_tool_calls,
            has_committed_frame,
        )
        .expect("the public mutation already prepared this ordinary source")
        .clone();
    let fresh = runtime.prepare_transcript_source(None);
    assert_eq!(handed_off.bytes, fresh.bytes);
    assert_eq!(handed_off.line_provenance, fresh.line_provenance);
    assert_eq!(handed_off.publication_entries, fresh.publication_entries);
    assert_eq!(handed_off.publication_owned_end, fresh.publication_owned_end);
    assert!(!handed_off.hard_line_starts.is_empty());
    assert_cached_source_matches_fresh(&mut runtime);
}

fn assert_no_current_compact_source(runtime: &mut TranscriptRuntime) {
    assert!(
        runtime
            .compact_transcript_source_cache
            .find(
                runtime.full_transcript_content_revision,
                runtime.layout.cols(),
                runtime.store.presentation_mode,
                runtime.store.collapse_tool_calls,
                runtime.has_committed_frame,
            )
            .is_none()
    );
}

#[test]
fn user_prompt_card_handoff_observes_later_semantic_and_presentation_changes() {
    let mut runtime = TranscriptRuntime::default();
    let skill = SkillTokenSpan::new(
        trogonai_harness_types::Span::new(0, 7).expect("ordered skill span"),
        "review",
        "skills/review",
        None,
    );
    runtime
        .write_user_prompt_card(UserTurn::new("$review this change"), false, &[skill])
        .expect("user card with resolved skill is retained");
    assert_cached_source_matches_fresh(&mut runtime);
    let prompt_revision = runtime.full_transcript_content_revision;

    runtime.stream_assistant_chunk(b"a later assistant answer\n");
    assert_ne!(runtime.full_transcript_content_revision, prompt_revision);
    assert_no_current_compact_source(&mut runtime);
    assert_cached_source_matches_fresh(&mut runtime);
    runtime.layout = transcript_test_layout(24, 24, 20);
    assert_cached_source_matches_fresh(&mut runtime);
    runtime.store.presentation_mode = PresentationMode::Minimal;
    assert_cached_source_matches_fresh(&mut runtime);
    runtime.has_committed_frame = true;
    assert_cached_source_matches_fresh(&mut runtime);
    assert!(runtime.set_transcript_presentation_depth(TranscriptDepth::Full));
    assert_cached_source_matches_fresh(&mut runtime);
    assert!(runtime.set_transcript_presentation_depth(TranscriptDepth::Inline));
    assert_cached_source_matches_fresh(&mut runtime);
}

#[test]
fn user_prompt_card_keeps_pending_resume_out_of_the_ordinary_cache() {
    let mut runtime = TranscriptRuntime::default();
    runtime.append_raw_transcript_entry(b"retained resume tail\n");
    runtime.store.pending_resume_source = Some(prepare_full_transcript_viewport_source(
        &runtime,
        b"complete resume history\nretained resume tail\n".to_vec(),
    ));
    runtime
        .write_user_prompt_card(UserTurn::new("queued while resuming"), true, &[])
        .expect("queued user card is retained");

    assert!(runtime.store.pending_resume_source.is_some());
    assert_no_current_compact_source(&mut runtime);
    assert_cached_source_matches_fresh(&mut runtime);
    assert_no_current_compact_source(&mut runtime);
}

#[test]
fn user_prompt_card_keeps_publication_ownership_out_of_the_ordinary_cache() {
    let mut runtime = TranscriptRuntime::default();
    let id = runtime.append_raw_transcript_entry(b"publication owner\n");
    let source = runtime.prepare_transcript_source(None);
    install_stable_anchor_for_test(&mut runtime, &source.bytes, test_selection(0), 0, 1, 1, 1);
    let mut identity = RetentionIdentity::capture(&runtime, &source);
    identity.publication_entries = vec![id];
    runtime.committed_retention_identity = identity;
    runtime
        .write_user_prompt_card(UserTurn::new("next prompt"), true, &[])
        .expect("next user card is retained");

    assert_eq!(
        runtime
            .committed_retention_identity()
            .expect("publication anchor is retained")
            .publication_entries,
        vec![id]
    );
    assert_no_current_compact_source(&mut runtime);
    assert_cached_source_matches_fresh(&mut runtime);
    assert_no_current_compact_source(&mut runtime);
}

#[test]
fn user_prompt_card_does_not_handoff_a_source_after_retention_prunes_its_anchor() {
    let mut runtime = TranscriptRuntime::default();
    let old_id = runtime.append_raw_transcript_entry(b"old anchored transcript\n");
    let source = runtime.prepare_transcript_source(None);
    install_stable_anchor_for_test(&mut runtime, &source.bytes, test_selection(0), 0, 4, 1, 1);
    runtime.store.max_retained_transcript_bytes = b"retained prompt".len();
    runtime
        .write_user_prompt_card(UserTurn::new("retained prompt"), true, &[])
        .expect("replacement prompt is retained");

    assert!(runtime.entries().iter().all(|entry| entry.id() != old_id));
    assert_eq!(
        runtime.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Invalid
    );
    assert_no_current_compact_source(&mut runtime);
    assert_cached_source_matches_fresh(&mut runtime);
}

#[test]
fn user_prompt_card_does_not_handoff_a_source_after_a_same_epoch_rewrite() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(24, 10, 6),
        ..TranscriptRuntime::default()
    };
    runtime.stream_assistant_chunk(b"alpha beta gamma delta epsilon zeta eta theta");
    let committed_flow = runtime.store.transcript.clone();
    let committed_cursor = (runtime.store.cursor_row, runtime.store.cursor_col);
    install_stable_anchor_for_test(
        &mut runtime,
        &committed_flow,
        test_selection(0),
        0,
        committed_cursor.0,
        committed_cursor.1,
        1,
    );
    runtime.append_semantic_notice(SemanticNotice::new(
        "response",
        NoticeTone::Cancelled,
        "Interrupted by user",
    ));
    runtime
        .write_user_prompt_card(UserTurn::new("queued prompt"), true, &[])
        .expect("prompt survives same-epoch rewrite");

    let TranscriptCommitState::Stable(anchor) = &runtime.transcript_commit_state else {
        panic!("same-epoch recovery anchor must survive");
    };
    assert!(anchor.normal_buffer_recovery_pending);
    assert_no_current_compact_source(&mut runtime);
    assert_cached_source_matches_fresh(&mut runtime);
}

#[test]
fn compact_cache_hit_refreshes_cursor_metadata_and_clear_releases_entries() {
    let mut runtime = TranscriptRuntime::default();
    runtime.append_raw_bytes_entry(b"cached row\n");
    let first = runtime.cached_transcript_source();
    assert!(!first.hard_line_starts.is_empty());

    runtime.store.cursor_row = 7;
    runtime.store.cursor_col = 9;
    runtime.store.replaceable_row = 6;
    let reused = runtime.cached_transcript_source();

    assert_eq!(reused.preview.cursor_row, 7);
    assert_eq!(reused.preview.cursor_col, 9);
    assert_eq!(reused.preview.replaceable_row, 6);
    assert_eq!(reused.replaceable_row, 6);
    assert_eq!(
        runtime.compact_transcript_source_cache.entries.iter().flatten().count(),
        1
    );

    runtime.clear_transcript();
    assert!(
        runtime
            .compact_transcript_source_cache
            .entries
            .iter()
            .all(Option::is_none)
    );
}

#[test]
fn pending_resume_source_indexes_once_and_rebuilds_atomically_for_width() {
    let mut runtime = TranscriptRuntime::default();
    let bytes = b"resume row\n".repeat(5000);
    runtime.store.pending_resume_source = Some(prepare_full_transcript_viewport_source(&runtime, bytes));
    let original_bytes = runtime.pending_resume_flow().as_ptr();
    let polls = Cell::new(0);
    let mut cancelled = BuildCheckpoint::init(|| {
        polls.set(polls.get() + 1);
        true
    });

    assert!(matches!(
        runtime.pending_resume_source_interruptible(Some(&mut cancelled)),
        Err(BuildCheckpointError::InputPending)
    ));
    assert!(
        runtime
            .store
            .pending_resume_source
            .as_ref()
            .expect("pending source")
            .hard_line_starts
            .is_empty()
    );
    assert_eq!(runtime.pending_resume_flow().as_ptr(), original_bytes);

    let mut build = BuildCheckpoint::init(|| false);
    let indexed_starts = runtime
        .pending_resume_source_interruptible(Some(&mut build))
        .expect("line index builds")
        .expect("pending source")
        .hard_line_starts
        .as_ptr();
    let reuse_polls = Cell::new(0);
    let mut reuse = BuildCheckpoint::init(|| {
        reuse_polls.set(reuse_polls.get() + 1);
        false
    });
    let reused = runtime
        .pending_resume_source_interruptible(Some(&mut reuse))
        .expect("indexed source is reused")
        .expect("pending source");
    assert_eq!(reused.hard_line_starts.as_ptr(), indexed_starts);
    assert_eq!(reuse_polls.get(), 1);

    runtime.layout = Layout::from_size(runtime.layout.rows(), 81, 4).expect("valid resized layout");
    let before_resize = runtime.store.pending_resume_source.as_ref().expect("pending source");
    let before_resize_columns = before_resize.columns;
    let before_resize_bytes = before_resize.bytes.as_ptr();
    let mut resize_cancelled = BuildCheckpoint::init(|| true);
    assert!(matches!(
        runtime.pending_resume_source_interruptible(Some(&mut resize_cancelled)),
        Err(BuildCheckpointError::InputPending)
    ));
    let after_cancel = runtime.store.pending_resume_source.as_ref().expect("pending source");
    assert_eq!(after_cancel.columns, before_resize_columns);
    assert_eq!(after_cancel.bytes.as_ptr(), before_resize_bytes);
}

#[test]
fn frame_source_tracks_focus_and_omits_the_requested_entry() {
    let mut runtime = TranscriptRuntime::default();
    let focused = runtime.append_raw_bytes_entry(b"focused row\n");
    let omitted = runtime.append_raw_bytes_entry(b"omitted row\n");
    let mut checkpoint = BuildCheckpoint::init(|| false);

    let source = runtime
        .prepare_transcript_source_for_frame_interruptible(Some(focused), Some(omitted), Some(&mut checkpoint))
        .expect("frame source prepares");

    assert_eq!(source.tracked_entry_id, Some(focused));
    assert!(source.bytes.windows(11).any(|value| value == b"focused row"));
    assert!(!source.bytes.windows(11).any(|value| value == b"omitted row"));
}

fn status_styles() -> Styles<'static> {
    Styles {
        system_notice_text_style: b"<normal>",
        reset_style: b"<reset>",
        red_style: b"<red>",
        cancelled_text_style: b"<hint>",
        notice_warning_style: b"<warning>",
        ..Styles::default()
    }
}

fn lifecycle_id(turn: u64, call: &str) -> ToolLifecycleId {
    ToolLifecycleId::new(
        TurnId::new(turn),
        ToolCallId::new(call).expect("test call identity is valid"),
    )
}

fn historical_call(id: &str, name: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("test call identity is valid"),
        ToolName::new(name).expect("test tool name is valid"),
        arguments_json.to_owned(),
    )
}

fn historical_result(id: &str, name: &str, status: PersistedToolStatus, output: &str) -> PersistedToolResult {
    PersistedToolResult::new(
        ToolCallId::new(id).expect("test call identity is valid"),
        ToolName::new(name).expect("test tool name is valid"),
        status,
        output,
    )
}

#[test]
fn historical_tool_detail_insertion_is_sorted_and_replaces_in_place() {
    let mut runtime = TranscriptRuntime::default();
    for entry_id in [30, 10, 20] {
        runtime.attach_historical_tool_detail(
            entry_id,
            &historical_call("call", "read_file", "{}"),
            ToolActivityKind::Read,
            &historical_result("call", "read_file", PersistedToolStatus::Success, "result"),
        );
    }

    assert_eq!(
        runtime
            .store
            .command
            .tool_details
            .iter()
            .map(|detail| detail.entry_id)
            .collect::<Vec<_>>(),
        vec![10, 20, 30]
    );
    assert!(runtime.tool_detail_for_entry(9).is_none());
    assert_eq!(
        runtime.tool_detail_for_entry(20).map(|detail| detail.entry_id),
        Some(20)
    );
    assert!(runtime.tool_detail_for_entry(31).is_none());

    runtime.attach_historical_tool_detail(
        20,
        &historical_call("updated-call", "list_files", r#"{"path":"src"}"#),
        ToolActivityKind::List,
        &historical_result(
            "updated-call",
            "list_files",
            PersistedToolStatus::Success,
            "updated result",
        ),
    );
    assert_eq!(runtime.store.command.tool_details.len(), 3);
    let updated = runtime.tool_detail_for_entry(20).expect("updated detail");
    assert_eq!(updated.tool_name, "list_files");
    assert_eq!(updated.arguments_json.as_deref(), Some(r#"{"path":"src"}"#));
    assert_eq!(updated.result.as_deref(), Some("updated result"));
}

#[test]
fn historical_tool_detail_preserves_lifecycle_deferral_and_stored_result_metadata() {
    let mut runtime = TranscriptRuntime::default();
    let lifecycle = lifecycle_id(7, "stored");
    let stored = historical_result("stored", "read_file", PersistedToolStatus::Success, "preview")
        .remembering(ToolResultMemory::inline(100, 7, true).stored("result.txt", "preview"));
    runtime.attach_historical_tool_detail_with_lifecycle(
        2,
        &historical_call("stored", "read_file", r#"{"path":"a"}"#),
        ToolActivityKind::Read,
        &stored,
        Some(&lifecycle),
    );
    let detail = runtime.tool_detail_for_entry(2).expect("stored detail");
    assert_eq!(detail.lifecycle_id.as_ref(), Some(&lifecycle));
    assert_eq!(detail.outcome, Some(ToolOutcomeKind::Completed));
    assert_eq!(detail.result_handle.as_deref(), Some("result.txt"));
    assert!(runtime.has_stored_result_details());

    let deferred = PersistedToolResult::deferred(
        ToolCallId::new("deferred").expect("test call identity is valid"),
        ToolName::new("read_file").expect("test tool name is valid"),
        trogonai_harness_types::ToolDeferral::ContextChanged,
    );
    runtime.attach_historical_tool_detail(
        3,
        &historical_call("deferred", "read_file", "{}"),
        ToolActivityKind::Read,
        &deferred,
    );
    let detail = runtime.tool_detail_for_entry(3).expect("deferred detail");
    assert_eq!(detail.outcome, Some(ToolOutcomeKind::Deferred));
    assert!(detail.result.is_none());
    assert!(detail.result_handle.is_none());
}

#[test]
fn historical_command_helpers_retain_terminal_and_source_relationships() {
    let mut runtime = TranscriptRuntime::default();
    let lifecycle = lifecycle_id(8, "command");
    let mut block = command_output_runtime::CommandOutputBlock::default();
    block.entry_id = Some(40);
    block.lifecycle_id = Some(lifecycle.clone());
    block.live_entry_ids.push(41);
    block.source_entry_ids.push(42);
    runtime.store.command.command_output_blocks.push(block);
    runtime.attach_historical_tool_detail_with_lifecycle(
        4,
        &historical_call("command", "run_command", r#"{"command":"pwd"}"#),
        ToolActivityKind::Command,
        &historical_result("command", "run_command", PersistedToolStatus::Success, "done"),
        Some(&lifecycle),
    );
    runtime.attach_historical_command_output(4);
    assert_eq!(
        runtime
            .tool_detail_for_entry(4)
            .and_then(|detail| detail.command_output_entry_id),
        Some(40)
    );
    assert_eq!(runtime.detail_entry_id_for_command_output_source(42), Some(4));

    runtime.attach_historical_cancelled_command_detail(
        5,
        &historical_call("cancelled", "run_command", "{}"),
        Some("artifact.log"),
        true,
    );
    let cancelled = runtime.tool_detail_for_entry(5).expect("cancelled detail");
    assert_eq!(cancelled.outcome, Some(ToolOutcomeKind::Cancelled));
    assert_eq!(cancelled.command_artifact_handle.as_deref(), Some("artifact.log"));
    assert_eq!(cancelled.command_output_entry_id, Some(40));

    runtime.attach_historical_tool_call_without_result(6, &historical_call("missing", "read_file", "{}"));
    assert_eq!(
        runtime.tool_detail_for_entry(6).and_then(|detail| detail.outcome),
        Some(ToolOutcomeKind::Failed)
    );
}

#[test]
fn command_process_history_without_output_gets_a_hidden_command_anchor() {
    let mut runtime = TranscriptRuntime::default();
    let result = historical_result("process", "run_command", PersistedToolStatus::Failure, "failed")
        .remembering(ToolResultMemory::inline(6, 6, false).ending(CommandProcessOutcome::Exited { code: 2 }));
    runtime.attach_historical_tool_detail(
        7,
        &historical_call("process", "run_command", "{}"),
        ToolActivityKind::Command,
        &result,
    );

    let detail = runtime.tool_detail_for_entry(7).expect("command detail");
    assert_eq!(detail.outcome, Some(ToolOutcomeKind::Completed));
    let anchor = detail.command_output_entry_id.expect("hidden anchor");
    assert_eq!(runtime.store.command.command_output_blocks.len(), 1);
    assert_eq!(runtime.store.command.command_output_blocks[0].entry_id, Some(anchor));
    assert!(!runtime.store.command.command_output_blocks[0].lines[0].visible);
}

#[test]
fn pruning_and_full_detail_clear_preserve_only_retained_owners() {
    let mut runtime = TranscriptRuntime::default();
    for entry_id in 1..=5 {
        runtime.attach_historical_tool_call_without_result(entry_id, &historical_call("call", "read_file", "{}"));
    }
    let retained: EntryIdSet = [2, 4].into_iter().collect();
    runtime.prune_tool_details_for_retained_entries(&retained);
    assert_eq!(
        runtime
            .store
            .command
            .tool_details
            .iter()
            .map(|detail| detail.entry_id)
            .collect::<Vec<_>>(),
        vec![2, 4]
    );

    runtime.transcript_depth = TranscriptDepth::Full;
    runtime.clear_full_transcript_details();
    assert!(runtime.store.command.tool_details.is_empty());
    assert_eq!(runtime.transcript_depth, TranscriptDepth::Inline);
}

fn started_tool(id: ToolLifecycleId, name: &str, activity_kind: ToolActivityKind) -> StartedTool {
    StartedTool {
        id,
        presentation_group: None,
        reconciles: None,
        tool_name: ToolName::new(name).expect("test tool name is valid"),
        activity_kind,
        arguments_json: None,
        place_after_current_transcript: false,
        resolved_display_target: None,
    }
}

#[test]
fn authoritative_identity_reconciliation_keeps_the_provisional_row_and_places_it_last() {
    let mut runtime = TranscriptRuntime::default();
    let provisional_id = lifecycle_id(7, "provisional");
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::Provisional(ProvisionalTool {
            id: provisional_id.clone(),
            presentation_group: Some(ToolPresentationGroupId::new(TurnId::new(7), StepId::new(11))),
            tool_name: Some(ToolName::new("terminal").expect("tool name")),
            activity_kind: ToolActivityKind::Command,
        }))
        .expect("provisional lifecycle applies");
    let entry_id = runtime
        .tool_activity_record(&provisional_id)
        .expect("provisional record")
        .entry
        .get();
    let notice_id = runtime.append_semantic_notice(SemanticNotice {
        topic: "permissions".to_owned(),
        tone: NoticeTone::Success,
        body: "Approved command".to_owned(),
        visibility: NoticeVisibility::FullOnly,
    });
    let authoritative_id = lifecycle_id(7, "authoritative");
    let transition = runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
            id: authoritative_id.clone(),
            presentation_group: Some(ToolPresentationGroupId::new(TurnId::new(7), StepId::new(12))),
            reconciles: Some(ToolCallId::new("provisional").expect("call identity")),
            tool_name: ToolName::new("terminal").expect("tool name"),
            activity_kind: ToolActivityKind::Command,
            arguments_json: Some(r#"{"action":"exec","command":"printf approved"}"#.to_owned()),
            place_after_current_transcript: true,
            resolved_display_target: None,
        }))
        .expect("authoritative lifecycle reconciles");

    assert_eq!(transition.applied_activity_kind, Some(ToolActivityKind::Command));
    assert!(runtime.tool_activity_record(&provisional_id).is_none());
    assert_eq!(
        runtime
            .tool_activity_record(&authoritative_id)
            .expect("authoritative record")
            .entry
            .get(),
        entry_id
    );
    assert_eq!(
        runtime.entries().last().map(TranscriptEntry::id),
        Some(entry_id),
        "place-after-current-transcript moves the existing row after the notice"
    );
    assert!(
        runtime.entries().iter().position(|entry| entry.id() == notice_id)
            < runtime.entries().iter().position(|entry| entry.id() == entry_id)
    );
    let detail = runtime
        .store
        .command
        .tool_details
        .iter()
        .find(|detail| detail.entry_id == entry_id)
        .expect("retained lifecycle detail");
    assert_eq!(detail.lifecycle_id.as_ref(), Some(&authoritative_id));
    assert!(detail.captured_command);
    assert_eq!(
        detail.presentation_group_id,
        Some(ToolPresentationGroupId::new(TurnId::new(7), StepId::new(11))),
        "the first valid presentation group remains authoritative"
    );
}

#[test]
fn authoritative_identity_collision_is_rejected_before_transcript_or_detail_mutation() {
    let mut runtime = TranscriptRuntime::default();
    let alias = lifecycle_id(8, "alias");
    let occupied = lifecycle_id(8, "occupied");
    for id in [&alias, &occupied] {
        runtime
            .apply_tool_lifecycle(ToolLifecycleEvent::Provisional(ProvisionalTool {
                id: id.clone(),
                presentation_group: None,
                tool_name: Some(ToolName::new("read_file").expect("tool name")),
                activity_kind: ToolActivityKind::Read,
            }))
            .expect("provisional lifecycle applies");
    }
    let transcript_before = runtime.store.transcript.clone();
    let details_before = runtime.store.command.tool_details.clone();
    let alias_entry = runtime.tool_activity_record(&alias).expect("alias record").entry;
    let occupied_entry = runtime.tool_activity_record(&occupied).expect("occupied record").entry;
    let mut started = started_tool(occupied.clone(), "list_files", ToolActivityKind::List);
    started.reconciles = Some(ToolCallId::new("alias").expect("call identity"));

    assert_eq!(
        runtime.apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(started)),
        Err(TranscriptRuntimeError::LifecycleReconciliationCollision)
    );
    assert_eq!(runtime.store.transcript, transcript_before);
    assert_eq!(runtime.store.command.tool_details, details_before);
    assert_eq!(
        runtime.tool_activity_record(&alias).map(|record| record.entry),
        Some(alias_entry)
    );
    assert_eq!(
        runtime.tool_activity_record(&occupied).map(|record| record.entry),
        Some(occupied_entry)
    );
}

#[test]
fn active_tool_cancellation_is_presented_without_closing_lifecycle_state() {
    let mut runtime = TranscriptRuntime::default();
    for (call, tool_name, activity_kind) in [
        ("read", "read_file", ToolActivityKind::Read),
        ("command", "run_command", ToolActivityKind::Command),
    ] {
        runtime
            .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(started_tool(
                lifecycle_id(1, call),
                tool_name,
                activity_kind,
            )))
            .expect("tool starts");
    }

    assert!(
        runtime
            .present_active_tool_cancellation()
            .expect("cancellation presentation succeeds")
    );
    assert_eq!(runtime.active_tool_activity_count(), 2);

    let rendered = runtime.prepare_transcript_source(None);
    assert_eq!(
        rendered
            .bytes
            .windows("What can trogonai do differently?".len())
            .filter(|window| *window == b"What can trogonai do differently?")
            .count(),
        2
    );
    assert!(!rendered.bytes.windows(7).any(|window| window == b"System:"));
    assert!(!rendered.bytes.windows(11).any(|window| window == b"Cancelling"));

    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::Terminal(FinishedTool {
            id: lifecycle_id(1, "command"),
            outcome: ToolOutcome::new(ToolOutcomeKind::Cancelled, "Cancelled sleep 30"),
            result: None,
            result_memory: None,
            command_artifact_handle: None,
        }))
        .expect("terminal cancellation settles one tool");
    assert_eq!(runtime.active_tool_activity_count(), 1);
}

#[test]
fn write_turn_cancellation_records_a_turn_cancellation_entry() {
    let mut runtime = TranscriptRuntime::default();
    let entry_id = runtime.write_turn_cancellation(true);
    assert!(entry_id > 0);
    assert_eq!(runtime.raw_entry_class(entry_id), Some(RawEntryClass::TurnCancellation));
}

#[test]
fn set_tool_command_metadata_updates_retained_detail() {
    let mut runtime = TranscriptRuntime::default();
    let id = lifecycle_id(9, "install");
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(started_tool(
            id.clone(),
            "install_skill",
            ToolActivityKind::Command,
        )))
        .expect("tool starts");
    let entry_id = runtime.tool_activity_record(&id).expect("record exists").entry.get();
    runtime
        .set_tool_command_metadata(&id, "npm install", "Installed skill")
        .expect("metadata update succeeds");
    let detail = runtime.tool_detail_for_entry(entry_id).expect("detail exists");
    assert_eq!(detail.command_display.as_deref(), Some("npm install"));
    assert_eq!(detail.command_action_label.as_deref(), Some("Installed skill"));
}

#[test]
fn cached_sources_observe_a_changed_tool_collapse_preference() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(80, 24, 20),
        ..TranscriptRuntime::default()
    };
    runtime.store.presentation_mode = PresentationMode::Minimal;
    let group = ToolPresentationGroupId::new(TurnId::new(1), StepId::new(1));
    apply_completed_read_for_finality_test(&mut runtime, 1, "first", Some(group));
    apply_completed_read_for_finality_test(&mut runtime, 1, "second", Some(group));
    let expanded = runtime.cached_transcript_source();
    assert!(String::from_utf8_lossy(&expanded.bytes).contains("Read finality fixture"));
    runtime.store.collapse_tool_calls = true;
    let collapsed = runtime.cached_transcript_source();
    assert!(!String::from_utf8_lossy(&collapsed.bytes).contains("Read finality fixture"));
    runtime.store.collapse_tool_calls = false;
    assert_eq!(runtime.cached_transcript_source().bytes, expanded.bytes);
}

#[test]
fn command_rows_reclip_to_the_live_width_across_lifecycle_states() {
    let command = format!("printf '{}' && sleep 1 && printf '{}'", "x".repeat(60), "y".repeat(60));
    let frozen = format!("{}...", &command[..117]);
    let full_tail = "y".repeat(60);
    let rendered = |runtime: &mut TranscriptRuntime| {
        crate::transcript_blocks::strip_ansi(&String::from_utf8_lossy(&runtime.prepare_transcript_source(None).bytes))
    };
    let mut runtime = TranscriptRuntime::default();
    runtime.store.presentation_mode = PresentationMode::Minimal;
    runtime.layout = transcript_test_layout(200, 30, 26);

    let live = lifecycle_id(1, "cmd-live");
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(started_tool(
            live.clone(),
            "shell",
            ToolActivityKind::Command,
        )))
        .expect("tool starts");
    runtime
        .set_tool_command_metadata(&live, &command, "Ran")
        .expect("metadata update succeeds");
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::Progress {
            id: live.clone(),
            text: format!("\u{25cf} Running {frozen}"),
        })
        .expect("progress applies");
    let out = rendered(&mut runtime);
    assert!(out.contains(&format!("Running {command}")), "{out}");
    assert!(!out.contains(&frozen), "{out}");

    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::Terminal(FinishedTool {
            id: live,
            outcome: ToolOutcome::new(ToolOutcomeKind::Completed, format!("Ran {frozen}")),
            result: None,
            result_memory: None,
            command_artifact_handle: None,
        }))
        .expect("tool settles");
    let out = rendered(&mut runtime);
    assert!(out.contains(&format!("Ran {command}")), "{out}");
    assert!(!out.contains(&frozen), "{out}");

    let failed = lifecycle_id(1, "cmd-failed");
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(started_tool(
            failed.clone(),
            "shell",
            ToolActivityKind::Command,
        )))
        .expect("tool starts");
    runtime
        .set_tool_command_metadata(&failed, &command, "Ran")
        .expect("metadata update succeeds");
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::Terminal(FinishedTool {
            id: failed,
            outcome: ToolOutcome::new(ToolOutcomeKind::Completed, format!("Exited 1 {frozen}")),
            result: None,
            result_memory: None,
            command_artifact_handle: None,
        }))
        .expect("tool settles");
    let out = rendered(&mut runtime);
    assert!(out.contains(&format!("Exited 1 {command}")), "{out}");
    assert!(!out.contains(&frozen), "{out}");

    runtime.layout = transcript_test_layout(90, 30, 26);
    let out = rendered(&mut runtime);
    assert!(!out.contains(&full_tail), "{out}");
    runtime.layout = transcript_test_layout(200, 30, 26);
    let out = rendered(&mut runtime);
    assert!(out.contains(&format!("Exited 1 {command}")), "{out}");
}

#[test]
fn native_history_and_recovery_pending_follow_commit_state() {
    let mut runtime = TranscriptRuntime::default();
    assert!(!runtime.native_history_active());
    assert!(!runtime.normal_buffer_recovery_pending());
    assert!(!runtime.history_catchup_pending());

    runtime.transcript_commit_state = TranscriptCommitState::Stable(CommittedTranscriptAnchor {
        history_visual_offset: 4,
        normal_buffer_recovery_pending: true,
        history_catchup_pending: true,
        ..stable_anchor(b"history\n", 1)
    });
    assert!(runtime.native_history_active());
    assert!(runtime.normal_buffer_recovery_pending());
    assert!(runtime.history_catchup_pending());
}

#[test]
fn terminal_lifecycle_retains_result_and_associates_matching_command_output() {
    let mut runtime = TranscriptRuntime::default();
    let id = lifecycle_id(3, "command");
    let mut started = started_tool(id.clone(), "run_command", ToolActivityKind::Command);
    started.arguments_json = Some(r#"{"command":"printf hi"}"#.to_owned());
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(started))
        .expect("command starts");
    runtime
        .write_command_output_chunk_for_lifecycle(Styles::default(), Some(&id), Stream::Stdout, b"hi\n", true)
        .expect("command output is retained");
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::Terminal(FinishedTool {
            id: id.clone(),
            outcome: ToolOutcome::new(ToolOutcomeKind::Completed, "Ran printf"),
            result: Some("hi".to_owned()),
            result_memory: Some(ToolResultMemory::inline(2, 2, false)),
            command_artifact_handle: Some("artifact-3".to_owned()),
        }))
        .expect("command terminal applies");

    let record = runtime
        .tool_activity_record(&id)
        .expect("terminal record remains until batch cleanup");
    assert_eq!(record.phase, ToolLifecyclePhase::Terminal);
    let detail = runtime
        .store
        .command
        .tool_details
        .iter()
        .find(|detail| detail.entry_id == record.entry.get())
        .expect("terminal detail");
    assert_eq!(detail.result.as_deref(), Some("hi"));
    assert_eq!(detail.command_artifact_handle.as_deref(), Some("artifact-3"));
    assert_eq!(detail.outcome, Some(ToolOutcomeKind::Completed));
    assert_eq!(
        detail.command_output_entry_id,
        command_output_entry_id_for_lifecycle(&runtime.store, &id)
    );
    assert!(detail.command_output_entry_id.is_some());
}

#[test]
fn paused_turn_releases_rows_without_fencing_the_resumable_turn() {
    let mut runtime = TranscriptRuntime::default();
    let id = lifecycle_id(9, "waiting");
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(started_tool(
            id.clone(),
            "read_file",
            ToolActivityKind::Read,
        )))
        .expect("tool starts");
    let entry_id = runtime.tool_activity_record(&id).expect("active record").entry.get();
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::TurnFinished(TurnFinished {
            turn: TurnId::new(9),
            outcome: TurnPresentationOutcome::Paused,
        }))
        .expect("paused turn releases its lifecycle");

    assert!(runtime.tool_activity_record(&id).is_none());
    assert!(!runtime.is_lifecycle_pinned(entry_id));
    assert_eq!(runtime.finalized_tool_turn_watermark(), TurnId::new(0));
    assert_eq!(
        runtime.lifecycle_state.admit_start(&lifecycle_id(9, "resumed")),
        StartAdmission::Accepted
    );
    assert!(
        runtime
            .tool_status_entry_label(entry_id)
            .expect("preserved status")
            .windows(b"preserved for recovery".len())
            .any(|window| window == b"preserved for recovery")
    );
}

#[test]
fn failing_lifecycle_batch_cleanup_leaves_every_prior_pin_and_record_unchanged() {
    let mut runtime = TranscriptRuntime::default();
    let first = lifecycle_id(12, "first");
    let second = lifecycle_id(12, "second");
    for id in [&first, &second] {
        runtime
            .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(started_tool(
                id.clone(),
                "read_file",
                ToolActivityKind::Read,
            )))
            .expect("tool starts");
    }
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::TurnFinished(TurnFinished {
            turn: TurnId::new(12),
            outcome: TurnPresentationOutcome::Completed,
        }))
        .expect("turn finish stages cleanup");
    let first_entry = runtime.tool_activity_record(&first).expect("first record").entry.get();
    let second_entry = runtime
        .tool_activity_record(&second)
        .expect("second record")
        .entry
        .get();
    let second_index = runtime
        .store
        .command
        .entries
        .index_of(second_entry)
        .expect("second status");
    let mut second_status = runtime.store.command.entries.get_mut(second_index);
    let TranscriptEntry::RawBytes { lifecycle_pinned, .. } = &mut *second_status else {
        panic!("lifecycle status must be raw bytes");
    };
    *lifecycle_pinned = false;
    drop(second_status);
    let transcript_before = runtime.store.transcript.clone();

    assert_eq!(
        runtime.finish_lifecycle_batch(),
        Err(TranscriptStoreError::MissingLifecycleTranscriptPin.into())
    );
    assert!(
        runtime.is_lifecycle_pinned(first_entry),
        "the valid first release was made only in the discarded shadow"
    );
    assert!(!runtime.is_lifecycle_pinned(second_entry));
    assert_eq!(runtime.store.transcript, transcript_before);
    assert_eq!(runtime.tool_activity_record_count(), 2);
    assert_eq!(runtime.finalized_tool_turn_watermark(), TurnId::new(0));
}

#[test]
fn lifecycle_anchor_policy_and_status_accessors_preserve_frame_intent() {
    let mut runtime = TranscriptRuntime::default();
    let id = lifecycle_id(14, "read");
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(started_tool(
            id.clone(),
            "read_file",
            ToolActivityKind::Read,
        )))
        .expect("start");

    let entry = runtime.focused_tool_entry_id().expect("focused entry");
    assert_eq!(runtime.focused_tool_activity_kind(), Some(ToolActivityKind::Read));
    assert_eq!(
        lifecycle_event_turn_id(&ToolLifecycleEvent::Progress {
            id: id.clone(),
            text: "reading".into(),
        }),
        TurnId::new(14)
    );

    runtime
        .apply_tool_lifecycle_preserving_normal_buffer_anchor(ToolLifecycleEvent::TurnFinished(TurnFinished {
            turn: TurnId::new(14),
            outcome: TurnPresentationOutcome::Completed,
        }))
        .expect("finish");
    assert_eq!(runtime.store.reconciliation, None);
    assert_eq!(entry, 1);
    assert_eq!(runtime.focused_tool_entry_id(), None);

    runtime
        .worker_status_state()
        .set_api("provider unavailable", trogonai_harness_output::Tone::Danger);
    assert!(matches!(
        runtime.activity_projection(),
        ActivityProjection::TurnThinking { ref label, .. }
            if label == "provider unavailable"
    ));
}

fn test_frame_commit_result(
    committed_rows: u16,
    shadow_state: crate::terminal_diff::ShadowCommitState,
) -> FrameCommitResult {
    FrameCommitResult {
        bytes_written: 1,
        changed_cells: 1,
        full_repaint: false,
        terminal_scroll_rows_committed: committed_rows,
        scroll_commit_receipt: None,
        scroll_attribution: FrameScrollAttribution::default(),
        document_append_committed: false,
        committed_cursor_row: 1,
        committed_cursor_col: 1,
        committed_cursor_visible: true,
        shadow_state,
        next_invalidation: FrameInvalidationSet::empty(),
    }
}

fn entry_index(runtime: &TranscriptRuntime, entry_id: u32) -> Option<usize> {
    runtime.entries().iter().position(|entry| entry.id() == entry_id)
}

#[test]
fn resolved_target_accessors_report_projection_geometry_and_apply_it() {
    let mut selection = test_selection(0);
    selection.top_row = 2;
    selection.bottom_row = 5;
    selection.last_visible_row = 4;
    let target = TransitionTarget {
        body_disposition: TranscriptBodyDisposition::Paint,
        selection,
        visual_offset: 0,
        history_visual_offset: 0,
        source_endpoint_visual_offset: 0,
        total_visual_rows: 3,
        cursor_row: 4,
        cursor_col: 7,
        measured_history_origin: None,
        normal_buffer_recovery_pending: false,
        history_catchup_pending: false,
        staged_flow_end: None,
        projection_staged: false,
        hold_staged: false,
    };
    let resolved = ResolvedTranscriptTarget {
        target,
        target_layout: CommittedLayoutSnapshot {
            transcript_area: FrameRect { top: 2, bottom: 5 },
            ..CommittedLayoutSnapshot::default()
        },
        scroll_plan: FrameScrollPlan::none(8, 1),
        scroll_facts: TranscriptScrollFacts::default(),
        accepted: AcceptedTranscriptRows::default(),
        source_endpoint_cursor_row: 1,
        source_endpoint_cursor_col: 1,
        destructive_invalidation: false,
        activity_overlay_active: false,
        borrows_pending_resume: false,
    };
    let plan_runtime = TranscriptRuntime {
        layout: Layout::from_geometry(8, 40, 5, 6, 7, 8, 8),
        ..TranscriptRuntime::default()
    };
    let mut plan = test_paint_plan(&plan_runtime, test_selection(0));

    assert_eq!(resolved.selection(), selection);
    assert_eq!(resolved.cursor_row(), 4);
    assert_eq!(resolved.cursor_col(), 7);
    assert_eq!(resolved.body_disposition(), TranscriptBodyDisposition::Paint);
    assert_eq!(resolved.occupied_transcript_rows(), 3);
    resolved.apply_to_paint_plan(&mut plan);
    assert_eq!(plan.viewport, selection);
    assert_eq!(plan.cursor_target.expect("cursor").row, 4);
    assert_eq!(plan.cursor_target.expect("cursor").col, 7);
}

#[test]
fn width_shrink_uses_shadow_reflow_to_budget_one_history_row() {
    let mut shadow = Grid::new(10, 8).expect("grid");
    shadow
        .feed(b"\x1b[1;1H1234567890\x1b[2;1Habcdefghij\x1b[3;1H")
        .expect("feed");
    let mut selection = test_selection(0);
    selection.top_row = 1;
    selection.bottom_row = 2;
    selection.last_visible_row = 2;
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(4, 5, 2, 3, 3, 4, 4),
        committed_frame_layout: CommittedLayoutSnapshot {
            layout_id: 9,
            transcript_area: FrameRect { top: 1, bottom: 2 },
            terminal_rows: 8,
            terminal_cols: 10,
            ..CommittedLayoutSnapshot::default()
        },
        ..TranscriptRuntime::default()
    };
    let mut anchor = stable_anchor(b"", 9);
    anchor.selection = selection;
    runtime.transcript_commit_state = TranscriptCommitState::Stable(anchor);
    runtime.viewport.owned_top_row = 1;
    runtime.viewport.viewport_clear_pending = true;

    assert_eq!(runtime.estimated_reflowed_cursor_row(&shadow, 5), Some(5));
    assert_eq!(
        runtime.calculate_anchor_resize_reflow_scroll_rows(&shadow, selection),
        1
    );
}

#[test]
fn preserved_row_acknowledgment_clamps_stale_boundaries_even_without_release() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(5, 80, 5, 5, 5, 5, 5),
        ..TranscriptRuntime::default()
    };
    runtime.viewport.owned_top_row = 8;
    runtime.viewport.viewport_top_row = 9;
    let none = FrameScrollPlan::none(5, 8);

    runtime.ack_preserved_row_release(none, 0).expect("valid plan");

    assert_eq!(runtime.viewport.owned_top_row, 5);
    assert_eq!(runtime.viewport.viewport_top_row, 5);
}

#[test]
fn tracked_area_paint_and_extra_rows_defer_frame_mutation() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(8, 40, 4, 5, 6, 7, 8),
        ..TranscriptRuntime::default()
    };
    runtime.viewport.owned_top_row = 1;
    runtime.append_raw_transcript_entry(b"first\n");
    let tracked = runtime.append_raw_transcript_entry(b"tracked\n");
    let prepared = runtime
        .prepare_transcript_surface_paint_for_area_tracking_entry(FrameRect { top: 1, bottom: 4 }, Some(tracked));
    let mut footer = FooterViewport {
        has_frame: true,
        ..FooterViewport::default()
    };

    assert_eq!(prepared.tracked_entry_id, Some(tracked));
    assert_eq!(prepared.tracked_entry_row, Some(3));
    runtime
        .update_extra_input_rows(&mut footer, 3)
        .expect("valid invalidation");

    assert_eq!(runtime.viewport.extra_input_rows, 3);
    assert!(runtime.transcript_band_dirty);
    assert!(footer.externally_invalidated);
    let invalidations = runtime.render_requests.pending_invalidations();
    assert_eq!(invalidations.len, 1);
    assert_eq!(invalidations.ranges()[0].top, 1);
    assert_eq!(invalidations.ranges()[0].bottom, 8);
}

#[test]
fn visual_selection_offset_sums_prior_rows_and_partial_skip() {
    let mut selection = test_selection(2);
    selection.partial_skip_rows = 3;

    assert_eq!(visual_offset_for_selection(&[2, 4, 8], selection), 9);
}

#[test]
fn append_raw_bytes_entry_stamps_monotonic_ids_from_one() {
    let mut runtime = TranscriptRuntime::default();

    let first = runtime.append_raw_bytes_entry(b"first");
    let second = runtime.append_raw_bytes_entry(b"second");

    assert_eq!((first, second), (1, 2));
    assert_eq!(runtime.entries().len(), 2);
    assert_eq!(runtime.entries()[0].id(), 1);
    assert!(matches!(
        &runtime.entries()[0],
        TranscriptEntry::RawBytes { bytes, .. } if bytes == b"first"
    ));
}

#[test]
fn classified_raw_insertions_preserve_order_clamp_indices_and_require_a_raw_anchor() {
    let mut runtime = TranscriptRuntime::default();
    let first = runtime.append_raw_bytes_entry_classified(b"first", RawEntryClass::UnknownRaw);
    let user = runtime.append_user_turn_owned(UserTurn::new("prompt"));
    let after = runtime
        .insert_raw_bytes_entry_classified_after(first, b"after", RawEntryClass::QuestionResolution)
        .expect("raw anchor");
    let clamped = runtime.insert_raw_bytes_entry_classified_at(usize::MAX, b"last", RawEntryClass::SubagentStatus);

    assert_eq!(
        runtime.entries().iter().map(TranscriptEntry::id).collect::<Vec<_>>(),
        vec![first, after, user, clamped]
    );
    assert_eq!(runtime.raw_entry_class(after), Some(RawEntryClass::QuestionResolution));
    assert_eq!(runtime.raw_entry_class(clamped), Some(RawEntryClass::SubagentStatus));
    assert_eq!(
        runtime.insert_raw_bytes_entry_classified_after(user, b"not inserted", RawEntryClass::UnknownRaw,),
        None
    );
    assert_eq!(runtime.next_entry_id(), clamped.wrapping_add(1));
}

#[test]
fn writing_a_user_prompt_card_records_spacing_and_clears_shimmer() {
    let mut runtime = TranscriptRuntime::default();
    runtime.store.cursor_col = 4;
    runtime.shimmer_active = true;
    runtime.shimmer_is_overlay = true;
    runtime.paint_trace.shimmer_row = Some(3);

    let user_id = runtime
        .write_user_prompt_card(UserTurn::new("hello"), false, &[])
        .expect("prompt card");

    assert_eq!(runtime.entries().len(), 2);
    assert!(matches!(
        &runtime.entries()[0],
        TranscriptEntry::RawBytes {
            bytes,
            class: RawEntryClass::UnknownRaw,
            ..
        } if bytes == b"\n"
    ));
    assert!(matches!(
        &runtime.entries()[1],
        TranscriptEntry::UserTurn { id, turn, .. }
            if *id == user_id && turn.text == "hello"
    ));
    assert!(!runtime.store.transcript.is_empty());
    assert!(!runtime.shimmer_active);
    assert!(!runtime.shimmer_is_overlay);
    assert_eq!(runtime.paint_trace.shimmer_row, None);
    assert!(runtime.transcript_band_dirty);
}

#[test]
fn writing_a_user_prompt_card_obeys_the_paint_mutation_guard() {
    let mut runtime = TranscriptRuntime::default();
    runtime.begin_paint_silent();

    assert_eq!(
        runtime.write_user_prompt_card(UserTurn::new("blocked"), false, &[]),
        Err(TranscriptRuntimeError::PaintGuardViolated)
    );
    assert!(runtime.entries().is_empty());
}

#[test]
fn theme_retint_rewrites_owned_entries_only_and_preserves_identity() {
    let mut runtime = TranscriptRuntime::default();
    let status =
        runtime.append_raw_transcript_entry_classified(b"\x1b[38;5;252mstatus\x1b[39m\n", RawEntryClass::ToolStatus);
    let command = runtime
        .append_raw_transcript_entry_classified(b"\x1b[38;5;252mcommand\x1b[39m\n", RawEntryClass::CommandOutput);
    let assistant = runtime.append_assistant_turn_entry();
    runtime
        .lookup_assistant_segments(assistant)
        .expect("assistant")
        .text
        .extend_from_slice(b"\x1b[38;5;245mcode\x1b[39m\n");

    runtime
        .retint_entries_for_theme(
            &trogonai_harness_text::theme::Theme::trogonai_dark(),
            &trogonai_harness_text::theme::Theme::trogonai_light(),
        )
        .expect("retint");

    assert_eq!(
        runtime.entries().iter().map(TranscriptEntry::id).collect::<Vec<_>>(),
        vec![status, command, assistant]
    );
    assert!(matches!(
        &runtime.entries()[0],
        TranscriptEntry::RawBytes { bytes, .. }
            if bytes == b"\x1b[38;5;238mstatus\x1b[39m\n"
    ));
    assert!(matches!(
        &runtime.entries()[1],
        TranscriptEntry::RawBytes { bytes, .. }
            if bytes == b"\x1b[38;5;252mcommand\x1b[39m\n"
    ));
    assert!(matches!(
        &runtime.entries()[2],
        TranscriptEntry::AssistantTurn { segments, .. }
            if segments.text == b"\x1b[38;5;247mcode\x1b[39m\n"
    ));
}

#[test]
fn commit_source_reconciliation_preserves_only_safe_same_epoch_rewrites() {
    let mut runtime = TranscriptRuntime {
        committed_frame_layout: CommittedLayoutSnapshot {
            layout_id: 7,
            transcript_area: FrameRect { top: 1, bottom: 20 },
            terminal_rows: 24,
            terminal_cols: 80,
            ..CommittedLayoutSnapshot::default()
        },
        transcript_commit_state: TranscriptCommitState::Stable(stable_anchor(b"committed flow", 7)),
        ..TranscriptRuntime::default()
    };

    runtime.reconcile_transcript_commit_source_with_rewrite_mode(
        b"rewritten flow",
        false,
        "same epoch rewrite",
        TranscriptSourceRewriteMode::PreserveSameEpoch,
    );
    assert!(matches!(
        &runtime.transcript_commit_state,
        TranscriptCommitState::Stable(CommittedTranscriptAnchor {
            normal_buffer_recovery_pending: true,
            ..
        })
    ));

    runtime.transcript_commit_state = TranscriptCommitState::Stable(stable_anchor(b"committed flow", 7));
    runtime.reconcile_transcript_commit_source(b"rewritten flow", false, "strict rewrite");
    assert!(matches!(
        runtime.transcript_commit_state,
        TranscriptCommitState::Invalid
    ));

    runtime.transcript_commit_state = TranscriptCommitState::Stable(stable_anchor(b"committed flow", 7));
    runtime.committed_frame_layout.terminal_cols = 79;
    runtime.reconcile_transcript_commit_source_with_rewrite_mode(
        b"rewritten flow",
        false,
        "geometry changed",
        TranscriptSourceRewriteMode::PreserveSameEpoch,
    );
    assert!(matches!(
        runtime.transcript_commit_state,
        TranscriptCommitState::Invalid
    ));
}

#[test]
fn append_helpers_share_one_identity_sequence() {
    let mut runtime = TranscriptRuntime::default();

    let raw = runtime.append_raw_bytes_entry(b"banner");
    let user = runtime.append_user_turn_owned(UserTurn::new("hello"));
    let assistant = runtime.append_assistant_turn_entry();
    runtime
        .lookup_assistant_segments(assistant)
        .expect("assistant entry")
        .text
        .extend_from_slice(b"streaming");

    assert_eq!((raw, user, assistant), (1, 2, 3));
    assert!(matches!(
        &runtime.entries()[2],
        TranscriptEntry::AssistantTurn { segments, .. }
            if segments.text == b"streaming"
    ));
}

#[test]
fn classified_raw_updates_preserve_or_change_class_explicitly() {
    let mut runtime = TranscriptRuntime::default();
    let entry = runtime.append_raw_transcript_entry_classified(b"running\n", RawEntryClass::ToolStatus);

    assert!(runtime.update_raw_bytes_entry(entry, b"done\n"));
    assert_eq!(runtime.raw_entry_class(entry), Some(RawEntryClass::ToolStatus));
    assert!(runtime.set_raw_entry_class(entry, RawEntryClass::SubagentStatus));
    assert_eq!(runtime.raw_entry_class(entry), Some(RawEntryClass::SubagentStatus));
    assert!(!runtime.set_raw_entry_class(u32::MAX, RawEntryClass::ToolStatus));
}

#[test]
fn raw_transcript_entries_default_to_unknown_class() {
    let mut runtime = TranscriptRuntime::default();
    let entry = runtime.append_raw_transcript_entry(b"raw entry\n");

    assert_eq!(runtime.raw_entry_class(entry), Some(RawEntryClass::UnknownRaw));
}

#[test]
fn assistant_stream_opens_then_extends_the_trailing_turn() {
    let mut runtime = TranscriptRuntime::default();

    let first = runtime.stream_assistant_chunk(b"alpha ");
    let second = runtime.stream_assistant_chunk(b"beta");

    assert_eq!(first, second);
    assert_eq!(runtime.entries().len(), 1);
    assert!(matches!(
        &runtime.entries()[0],
        TranscriptEntry::AssistantTurn { segments, .. }
            if segments.text == b"alpha beta"
    ));
    assert_eq!(runtime.store.transcript, b"alpha beta");
}

#[test]
fn a_user_turn_ends_the_current_assistant_stream() {
    let mut runtime = TranscriptRuntime::default();

    runtime.stream_assistant_chunk(b"assistant A");
    runtime.append_user_turn_owned(UserTurn::new("next user prompt"));
    let after = runtime.stream_assistant_chunk(b"assistant B");

    assert_eq!(runtime.entries().len(), 3);
    assert_eq!(runtime.entries()[2].id(), after);
    assert!(matches!(
        &runtime.entries()[2],
        TranscriptEntry::AssistantTurn { segments, .. }
            if segments.text == b"assistant B"
    ));
}

#[test]
fn clear_transcript_preserves_the_next_entry_identity() {
    let mut runtime = TranscriptRuntime::default();
    runtime.append_raw_bytes_entry(b"first");
    runtime.clear_transcript();

    assert!(runtime.entries().is_empty());
    assert_eq!(runtime.append_raw_bytes_entry(b"second"), 2);
}

#[test]
fn command_output_records_span_callbacks_and_keeps_first_byte_ownership() {
    let mut runtime = TranscriptRuntime::default();
    let styles = empty_styles();

    runtime
        .write_command_output_chunk(styles, Stream::Stdout, b"hel", true)
        .expect("first chunk");
    let first_entry_id = runtime.store.command.command_output_blocks[0].lines[0]
        .entry_id
        .expect("stdout entry");
    let intervening_entry_id =
        runtime.append_raw_transcript_entry_classified(b"intervening\n", RawEntryClass::UnknownRaw);
    runtime
        .write_command_output_chunk(styles, Stream::Stdout, b"lo\nnext\n", true)
        .expect("second chunk");

    let block = &runtime.store.command.command_output_blocks[0];
    assert_eq!(block.lines.len(), 2);
    assert_eq!(block.lines[0].text, b"hello");
    assert_eq!(block.lines[1].text, b"next");
    let second_entry_id = block.lines[1].entry_id.expect("second stdout entry");
    assert!(
        entry_index(&runtime, first_entry_id).expect("first")
            < entry_index(&runtime, intervening_entry_id).expect("intervening")
    );
    assert!(
        entry_index(&runtime, intervening_entry_id).expect("intervening")
            < entry_index(&runtime, second_entry_id).expect("second")
    );
}

#[test]
fn split_utf8_keeps_cross_stream_first_byte_ownership_and_prunes_pure_ansi() {
    let mut runtime = TranscriptRuntime::default();
    let styles = empty_styles();

    runtime
        .write_command_output_chunk(styles, Stream::Stdout, b"\xe2\x82", true)
        .expect("split stdout prefix");
    let stdout_entry_id = runtime.store.command.command_output_blocks[0].lines[0]
        .entry_id
        .expect("stdout entry");
    runtime
        .write_command_output_chunk(styles, Stream::Stderr, b"err\n", true)
        .expect("stderr chunk");
    let stderr_entry_id = runtime.store.command.command_output_blocks[0].lines[1]
        .entry_id
        .expect("stderr entry");
    runtime
        .write_command_output_chunk(styles, Stream::Stdout, b"\xac\n", true)
        .expect("stdout suffix");
    runtime
        .write_command_output_chunk(styles, Stream::Stdout, b"\x1b[31m", true)
        .expect("ansi chunk");
    runtime
        .flush_command_output_summary(styles, true)
        .expect("flush summary");

    let block = &runtime.store.command.command_output_blocks[0];
    assert_eq!(block.lines.len(), 2);
    assert_eq!(block.lines[0].text, "€".as_bytes());
    assert_eq!(block.lines[1].text, b"err");
    assert_eq!(block.lines[0].record_ordinal, 0);
    assert_eq!(block.lines[1].record_ordinal, 1);
    assert!(
        entry_index(&runtime, stdout_entry_id).expect("stdout")
            < entry_index(&runtime, stderr_entry_id).expect("stderr")
    );
}

#[test]
fn every_terminal_outcome_has_its_own_marker_and_style() {
    let styles = status_styles();
    let cases = [
        (
            ToolOutcomeKind::Completed,
            b"<normal>\xe2\x97\x8f<reset> done\n".as_slice(),
        ),
        (ToolOutcomeKind::Failed, b"<red>\xe2\x97\x8f<reset> done\n".as_slice()),
        (ToolOutcomeKind::Denied, b"<red>\xe2\x8a\x98<reset> done\n".as_slice()),
        (
            ToolOutcomeKind::Cancelled,
            b"<warning>\xe2\x96\xaa<reset> <hint>done<reset> \xc2\xb7 What can trogonai do differently?\n".as_slice(),
        ),
        (
            ToolOutcomeKind::Deferred,
            b"<warning>\xe2\x86\xbb<reset> done\n".as_slice(),
        ),
    ];

    for (kind, expected) in cases {
        assert_eq!(format_historical_tool_status_line(styles, kind, b"done"), expected);
    }
}

#[test]
fn leading_sgr_is_preserved_after_a_restyled_existing_marker() {
    let line = format_historical_tool_status_line(
        status_styles(),
        ToolOutcomeKind::Completed,
        b"\x1b[1m\x1b[2m\xe2\x97\x8f Ran command\x1b[0m",
    );

    assert_eq!(line, b"<normal>\xe2\x97\x8f<reset>\x1b[1m\x1b[2m Ran command\x1b[0m\n");
}

#[test]
fn an_unterminated_sgr_is_summary_text_not_a_prefix() {
    let line = format_historical_tool_status_line(status_styles(), ToolOutcomeKind::Failed, b"\x1b[31 broken");

    assert_eq!(line, b"<red>\xe2\x97\x8f<reset> \x1b[31 broken\n");
}

#[test]
fn completed_status_writer_records_classified_bytes_and_identity() {
    let mut runtime = TranscriptRuntime::default();
    runtime.set_command_output_render_policy(status_styles());

    let entry_id =
        runtime.write_completed_tool_status_returning_entry_id(ToolOutcomeKind::Denied, b"Not executed", true);

    assert_eq!(entry_id, 1);
    assert!(matches!(
        &runtime.entries()[0],
        TranscriptEntry::RawBytes {
            id,
            inline_hidden: false,
            bytes,
            class: RawEntryClass::ToolStatus,
            ..
        } if *id == entry_id && bytes == b"<red>\xe2\x8a\x98<reset> Not executed\n"
    ));
    assert_eq!(
        runtime.tool_status_entry_label(entry_id),
        Some(b"<red>\xe2\x8a\x98<reset> Not executed".as_slice())
    );
}

#[test]
fn unrecorded_status_advances_cursor_without_retaining_history() {
    let mut runtime = TranscriptRuntime::default();
    runtime.store.cursor_row = 1;
    runtime.store.cursor_col = 1;

    runtime.write_completed_tool_status(ToolOutcomeKind::Completed, b"done", false);

    assert!(runtime.entries().is_empty());
    assert!(runtime.store.transcript.is_empty());
    assert_eq!((runtime.store.cursor_row, runtime.store.cursor_col), (2, 1));
}

#[test]
fn turn_summary_records_compact_duration_tokens_and_dim_style() {
    let mut runtime = TranscriptRuntime::default();
    let summary = TurnSummary {
        duration: std::time::Duration::from_secs(130),
        tokens: TurnTokens {
            input: TokenCount::Exact(10_000),
            output: TokenCount::Exact(5_000),
        },
        ..TurnSummary::default()
    };

    let entry_id = runtime.append_turn_summary_entry(&summary);

    assert!(matches!(
        &runtime.entries()[0],
        TranscriptEntry::RawBytes {
            id,
            inline_hidden: false,
            bytes,
            class: RawEntryClass::TurnSummary,
            ..
        } if *id == entry_id
            && bytes == b"\x1b[38;5;245m  2m 10s (\xe2\x86\x9110k \xe2\x86\x935k)\x1b[0m\n"
    ));
}

#[test]
fn semantic_notice_replacement_preserves_identity_and_clears_the_pin() {
    let mut runtime = TranscriptRuntime::default();
    let entry_id = runtime.append_replaceable_semantic_notice(SemanticNotice {
        topic: "build".into(),
        tone: NoticeTone::Warning,
        body: "starting".into(),
        visibility: NoticeVisibility::CompactAndFull,
    });
    let created_at_ms = runtime.entries()[0].created_at_ms();

    assert!(
        runtime
            .replace_semantic_notice(
                entry_id,
                SemanticNotice {
                    topic: "deploy".into(),
                    tone: NoticeTone::Success,
                    body: "finished".into(),
                    visibility: NoticeVisibility::FullOnly,
                },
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
            body,
            visibility: NoticeVisibility::FullOnly,
            pending_replacement: false,
            ..
        } if *id == entry_id
            && *retained_created_at_ms == created_at_ms
            && topic == "deploy"
            && body == "finished"
    ));
    assert_eq!(
        runtime.replace_semantic_notice(
            entry_id,
            SemanticNotice::new("again", NoticeTone::Information, "ignored"),
        ),
        Err(TranscriptRuntimeError::Store(
            TranscriptStoreError::MissingNoticeReplacementPin
        ))
    );
}

#[test]
fn empty_notice_is_ignored_before_recording_or_painting() {
    let mut runtime = TranscriptRuntime::default();

    runtime.write_notice(SemanticNotice::new("build", NoticeTone::Information, ""), true);

    assert!(runtime.entries().is_empty());
    assert!(!runtime.transcript_band_dirty);
}

#[test]
fn transition_commit_keeps_unplanned_physical_scroll_as_recovery_debt() {
    let scroll_plan = frame_scroll_plan::merge(8, 1, 0, 2);
    let mut transition = TranscriptTransition {
        scroll_plan,
        document_append: FrameDocumentAppend::default(),
        history_settle_pending: false,
        document_append_bytes: Vec::new(),
        resize_reflow_rows: 0,
        semantic_rows: 2,
        semantic_progress_rows: 2,
        recovery_rebase: false,
        recovery_progress_compatible: true,
        recovery_tracks_semantic_progress: true,
        recovery_projection_deferred: false,
        body_disposition: TranscriptBodyDisposition::Paint,
        target_flow: Vec::new(),
        target_flow_owned: true,
        presentation_resume_bytes: Vec::new(),
        presentation_pending_wrap: false,
        presentation_valid: false,
        target_cache: Vec::new(),
        target_cache_unchanged: false,
        target_cache_origin_untrimmed: false,
        folded_summary_indices: Vec::new(),
        target_layout: CommittedLayoutSnapshot {
            terminal_rows: 8,
            terminal_cols: 40,
            ..CommittedLayoutSnapshot::default()
        },
        selection: ViewportSelection {
            top_row: 1,
            bottom_row: 4,
            start_line: 0,
            partial_skip_rows: 0,
            line_count: 2,
            last_visible_row: 4,
            last_visible_row_blank: false,
            tail_kind: None,
            replaceable_start_row: 0,
            split_active: false,
            split_prefix_lines: 0,
            split_suffix_start_line: 0,
        },
        visual_offset: 0,
        history_visual_offset: 0,
        source_endpoint_visual_offset: 0,
        total_visual_rows: 2,
        materialized: MaterializedEndpoint::default(),
        materialized_without_append: MaterializedEndpoint::default(),
        cursor_row: 4,
        cursor_col: 1,
        replaceable_last_line: false,
        replaceable_start: 0,
        replaceable_row: 4,
        trace_transcript_frame: false,
        trace_visible_rows: 4,
        measured_history_origin: None,
        row_provenance: Vec::new(),
        retention_identity: RetentionIdentity::default(),
        normal_buffer_recovery_pending: false,
        history_catchup_pending: false,
        consumed: false,
    };

    let result = test_frame_commit_result(
        scroll_plan.terminal_scroll_rows + 1,
        crate::terminal_diff::ShadowCommitState::Committed,
    );
    let commit = resolve_transcript_transition_commit(
        &transition,
        result,
        scroll_plan.commit(result.terminal_scroll_rows_committed),
    );
    assert_eq!(commit.accepted.semantic_rows, 2);
    assert_eq!(commit.remaining_semantic_rows, 0);
    assert_eq!(commit.remaining_unplanned_scroll_rows, 1);
    assert!(!commit.complete);
    assert!(!commit.stable);

    let mut runtime = TranscriptRuntime::default();
    runtime.viewport.owned_top_row = 1;
    runtime.viewport.viewport_top_row = 1;
    runtime.consume_frame_scroll_commit(scroll_plan, result, Some(&mut transition));
    let diagnostic = runtime.transcript_commit_diagnostic();
    assert_eq!(diagnostic.state, TranscriptCommitDiagnosticState::Recovering);
    assert_eq!(diagnostic.remaining_unplanned_scroll_rows, 1);
}

#[test]
fn pending_resume_publication_yields_after_a_bounded_row_batch() {
    let mut runtime = TranscriptRuntime::default();
    let prepared = PreparedTranscriptSurfacePaint {
        bytes: Vec::new(),
        visible_lines: Vec::new(),
        line_visual_rows: Vec::new(),
        line_provenance: Vec::new(),
        source_visual_row_offsets: vec![0],
        selected_visible_lines: Vec::new(),
        selected_line_visual_rows: Vec::new(),
        selected_line_provenance: Vec::new(),
        use_selected: false,
        selection: ViewportSelection {
            top_row: 1,
            bottom_row: 1,
            start_line: 0,
            partial_skip_rows: 0,
            line_count: 1,
            last_visible_row: 1,
            last_visible_row_blank: false,
            tail_kind: None,
            replaceable_start_row: 0,
            split_active: false,
            split_prefix_lines: 0,
            split_suffix_start_line: 0,
        },
        projection_area: FrameRect::default(),
        projection_visual_rows: None,
        projection_ends_with_newline: None,
        projection_cursor: None,
        projection_resume_bytes: Vec::new(),
        projection_resume_flow_offset: None,
        projection_resume_cursor_col: 1,
        projection_resume_pending_wrap: false,
        projection_start_flow_offset: None,
        total_lines: 0,
        transcript_ends_with_newline: false,
        bottom_reserved_rows: 0,
        tracked_entry_id: None,
        tracked_entry_row: None,
        replaceable_last_line: false,
        replaceable_start: 0,
        replaceable_row: 0,
        trace_transcript_frame: false,
        trace_visible_rows: 0,
        measured_history_origin: None,
        measured_history_origin_consumed: false,
        measured_resize_target_provenance: MeasuredResizeTargetProvenance::None,
        finality_candidates: Candidates::default(),
        row_provenance: Vec::new(),
        cursor: ViewportCursor {
            row: 1,
            col: 1,
            replaceable_row: 0,
        },
    };

    let uncapped = runtime.planned_transcript_rows(&prepared, 0, 0, 1_000, 0);
    assert_eq!(uncapped, 1_000);
    runtime.store.pending_resume_source = Some(prepare_full_transcript_viewport_source(&runtime, b"pending".to_vec()));
    let capped = runtime.planned_transcript_rows(&prepared, 0, 0, 1_000, 0);
    assert_eq!(capped, RESUME_PUBLICATION_ROWS_PER_FRAME as u16);
}

#[test]
fn history_offset_advances_only_after_the_matching_append_is_planned() {
    let deferred = resolve_planned_history_materialization(4, 12, 12, false, true);
    assert_eq!(deferred.visual_offset, 4);
    assert!(deferred.normal_buffer_recovery_pending);

    let caught_up = resolve_planned_history_materialization(4, 12, 12, true, true);
    assert_eq!(caught_up.visual_offset, 12);
    assert!(!caught_up.normal_buffer_recovery_pending);

    let bounded = resolve_planned_history_materialization(4, 8, 12, true, true);
    assert_eq!(bounded.visual_offset, 8);
    assert!(bounded.normal_buffer_recovery_pending);

    let non_advancing = resolve_planned_history_materialization(4, 4, 12, true, true);
    assert_eq!(non_advancing.visual_offset, 4);
    assert!(non_advancing.normal_buffer_recovery_pending);
}

#[test]
fn normal_buffer_recovery_replays_from_the_history_floor() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(8, 8, 4, 5, 6, 7, 8),
        ..TranscriptRuntime::default()
    };
    runtime.append_raw_transcript_entry(b"row-00\nrow-01\nrow-02\nrow-03\n");
    let source = runtime.prepare_transcript_source(None);
    let prepared =
        runtime.prepare_transcript_surface_paint_from_source_for_area(&source, FrameRect { top: 1, bottom: 4 });
    runtime.committed_frame_layout = CommittedLayoutSnapshot {
        layout_id: 7,
        transcript_area: FrameRect { top: 1, bottom: 4 },
        terminal_rows: 8,
        terminal_cols: 8,
        ..CommittedLayoutSnapshot::default()
    };
    runtime.transcript_commit_state = TranscriptCommitState::Stable(CommittedTranscriptAnchor {
        selection: prepared.selection,
        visual_offset: 2,
        history_visual_offset: 0,
        total_visual_rows: prepared.source_total_visual_rows(),
        flow: source.bytes.clone(),
        flow_materialized: true,
        cursor_row: prepared.cursor.row,
        cursor_col: prepared.cursor.col,
        occupied_last_row: prepared.selection.last_visible_row,
        occupied_last_row_blank: prepared.selection.last_visible_row_blank,
        layout_id: 7,
        measured_history_origin: None,
        row_provenance: Vec::new(),
        normal_buffer_recovery_pending: true,
        history_catchup_pending: false,
    });

    let base = runtime
        .resolve_transition_append_base(
            &prepared,
            1,
            TranscriptScrollFacts {
                source_compatible: true,
                ..TranscriptScrollFacts::default()
            },
            false,
            source.bytes.as_slice(),
            2,
        )
        .expect("valid replay")
        .expect("history append base");
    let replay = base.history_replay.expect("history replay");

    assert_eq!(base.visual_offset, 0);
    assert_eq!(base.cursor_row, 1);
    assert_eq!(replay.clear_rows, 2);
    assert_eq!(&source.bytes[replay.flow_start..replay.flow_end], b"row-00\nrow-01\n");
}

#[test]
fn frame_invalidations_move_into_one_request_snapshot() {
    let mut runtime = TranscriptRuntime::default();
    runtime.viewport.owned_top_row = 5;
    runtime
        .record_frame_invalidation(FrameInvalidationRange {
            top: 2,
            bottom: 4,
            reason: FrameInvalidationReason::ExternalClear,
        })
        .expect("record invalidation");
    runtime.normalize_frame_invalidations();
    assert!(runtime.frame_invalidations.ranges().is_empty());
    assert!(!runtime.render_requests.pending_invalidations().is_empty());
}

#[test]
fn resize_bottom_anchor_remains_pending_until_cancel_projection_reaches_it() {
    assert!(next_resize_bottom_anchor_pending(true, false, false, None, 20, 20,));
    assert!(!next_resize_bottom_anchor_pending(
        true,
        false,
        false,
        Some(TranscriptBlockKind::CancelNotice),
        20,
        20,
    ));
    assert!(next_resize_bottom_anchor_pending(true, true, true, None, 20, 20,));
}

#[test]
fn build_full_transcript_projection_opens_without_folded_command_output() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(24, 80, 20, 21, 22, 23, 24),
        ..TranscriptRuntime::default()
    };
    assert!(runtime.set_transcript_presentation_depth(TranscriptDepth::Full));
    assert!(runtime.full_transcript_active());
    assert_eq!(runtime.transcript_presentation_depth(), TranscriptDepth::Full);
    assert!(!runtime.set_transcript_presentation_depth(TranscriptDepth::Full));
}

#[test]
fn closing_full_transcript_forgets_viewport_and_anchor_state() {
    let mut runtime = TranscriptRuntime::default();
    runtime.restore_full_transcript_viewport(FullTranscriptViewportSnapshot {
        depth: TranscriptDepth::Full,
        scroll_rows: 9,
        follow_tail: false,
        anchor_entry_id: Some(41),
        anchor_pending: true,
        bookmark_entry_id: Some(40),
        bookmark_intra_row: 2,
        bookmark_pending: true,
        projection_cols: Some(80),
        ..FullTranscriptViewportSnapshot::default()
    });

    runtime.close_full_transcript_state();

    assert_eq!(runtime.transcript_presentation_depth(), TranscriptDepth::Inline);
    assert_eq!(
        runtime.snapshot_full_transcript_viewport(),
        FullTranscriptViewportSnapshot::default()
    );
}

#[test]
fn retargeting_full_transcript_anchor_preserves_its_pending_state() {
    let mut runtime = TranscriptRuntime::default();
    runtime.restore_full_transcript_viewport(FullTranscriptViewportSnapshot {
        depth: TranscriptDepth::Full,
        anchor_entry_id: Some(7),
        anchor_pending: true,
        ..FullTranscriptViewportSnapshot::default()
    });

    runtime.retarget_full_transcript_anchor(11);

    assert_eq!(runtime.full_transcript_anchor_entry_id(), Some(11));
    assert!(runtime.full_transcript_viewport.anchor_pending);
}

#[test]
fn full_transcript_scroll_uses_fixed_wheel_and_visible_page_rows() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(80, 12, 8),
        ..TranscriptRuntime::default()
    };
    runtime.viewport.owned_top_row = 3;
    runtime.restore_full_transcript_viewport(FullTranscriptViewportSnapshot {
        depth: TranscriptDepth::Full,
        scroll_rows: 10,
        follow_tail: true,
        bookmark_pending: true,
        ..FullTranscriptViewportSnapshot::default()
    });

    runtime.scroll_full_transcript(MouseWheel::Up, FullTranscriptScrollUnit::Wheel);
    assert_eq!(runtime.full_transcript_viewport.scroll_rows, 7);
    runtime.scroll_full_transcript(MouseWheel::Down, FullTranscriptScrollUnit::Page);

    assert_eq!(runtime.full_transcript_viewport.scroll_rows, 13);
    assert!(!runtime.full_transcript_viewport.follow_tail);
    assert!(!runtime.full_transcript_viewport.bookmark_pending);
}

#[test]
fn tail_viewport_request_invalidates_only_when_policy_changes() {
    let mut runtime = TranscriptRuntime::default();
    install_stable_anchor_for_test(&mut runtime, b"stable", test_selection(0), 0, 3, 1, 41);
    let request = TailViewportPolicy {
        rows_from_bottom: 2,
        prior_total_rows: Some(12),
        preserve_after_append: true,
    };

    runtime.request_tail_viewport(request);
    assert!(matches!(
        runtime.transcript_commit_state,
        TranscriptCommitState::Invalid
    ));

    install_stable_anchor_for_test(&mut runtime, b"stable", test_selection(0), 0, 3, 1, 42);
    runtime.tail_viewport_resolution = Some(TailOffsetResolution {
        start_visual_row: 1,
        rows_from_bottom: 2,
        max_rows_from_bottom: 3,
        total_rows: 7,
    });
    runtime.request_tail_viewport(request);

    assert!(matches!(
        runtime.transcript_commit_state,
        TranscriptCommitState::Stable(_)
    ));
    assert_eq!(runtime.resolved_tail_viewport(), None);
}

#[test]
fn an_indexed_full_transcript_paint_starts_at_its_visual_offset() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };
    runtime.append_raw_transcript_entry(b"row-00\nrow-01\nrow-02\nrow-03\nrow-04\nrow-05\nrow-06\nrow-07\n");
    let source = runtime.prepare_transcript_source(None);

    let prepared = transcript_painter::prepare_indexed_full_transcript_surface_paint_for_area(
        &mut runtime,
        &source,
        FrameRect { top: 1, bottom: 4 },
        2,
    )
    .expect("an offset inside the transcript projects");

    assert_eq!(prepared.selection.start_line, 2);
    assert_eq!(prepared.selection.partial_skip_rows, 0);
    assert_eq!(prepared.projection_visual_rows, Some(4));
}

#[test]
fn an_indexed_full_transcript_paint_refuses_an_offset_past_the_transcript() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };
    runtime.append_raw_transcript_entry(b"row-00\nrow-01\n");
    let source = runtime.prepare_transcript_source(None);

    for offset in [2, 3] {
        assert_eq!(
            transcript_painter::prepare_indexed_full_transcript_surface_paint_for_area(
                &mut runtime,
                &source,
                FrameRect { top: 1, bottom: 4 },
                offset,
            )
            .err(),
            Some(TranscriptPainterError::InvalidTranscriptTransition),
        );
    }
}

#[test]
fn tail_viewport_request_is_resolved_during_frame_preparation() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };
    runtime.append_raw_transcript_entry(b"row-00\nrow-01\nrow-02\nrow-03\nrow-04\nrow-05\nrow-06\nrow-07\n");
    let source = runtime.prepare_transcript_source(None);
    runtime.request_tail_viewport(TailViewportPolicy {
        rows_from_bottom: 2,
        prior_total_rows: None,
        preserve_after_append: false,
    });

    let prepared =
        runtime.prepare_transcript_surface_paint_from_source_for_frame(&source, FrameRect { top: 1, bottom: 4 }, false);
    let resolution = runtime
        .resolved_tail_viewport()
        .expect("frame preparation resolves the request");

    assert_eq!(resolution.rows_from_bottom, 2);
    assert_eq!(resolution.total_rows, prepared.source_total_visual_rows());
    assert_eq!(resolution.start_visual_row, resolution.max_rows_from_bottom - 2);
}

#[test]
fn full_transcript_primary_restore_classifies_content_and_geometry_debt() {
    let mut runtime = TranscriptRuntime {
        layout: Layout::from_geometry(24, 80, 20, 21, 22, 23, 24),
        ..TranscriptRuntime::default()
    };
    runtime.full_transcript_content_revision = 7;
    assert!(runtime.set_transcript_presentation_depth(TranscriptDepth::Full));
    assert_eq!(
        runtime.full_transcript_primary_restore(),
        FullTranscriptPrimaryRestore::Exact
    );

    runtime.terminal_reset_pending = true;
    assert_eq!(
        runtime.full_transcript_primary_restore(),
        FullTranscriptPrimaryRestore::Resized
    );

    runtime.full_transcript_content_revision = 8;
    assert_eq!(
        runtime.full_transcript_primary_restore(),
        FullTranscriptPrimaryRestore::ChangedResized
    );

    runtime.terminal_reset_pending = false;
    assert_eq!(
        runtime.full_transcript_primary_restore(),
        FullTranscriptPrimaryRestore::Changed
    );
}

#[test]
fn full_transcript_resize_restore_consumes_settled_resize_debt() {
    let mut runtime = TranscriptRuntime::default();
    runtime.render_requests.complete_resize_geometry(true);
    runtime.pending_resize_observation = Some(ResizeObservation {
        layout: runtime.layout,
        apply_after_ms: 17,
        expected_row: None,
        result: ResizeObservationResult::Unavailable,
        phase: ResizeObservationPhase::SettlePending,
    });
    runtime.terminal_reset_pending = true;
    runtime.resize_history_row_delta = Some(4);

    runtime.repaint_restored_primary_transcript_after_resize();

    assert!(!runtime.render_requests.pending_settled_width_reflow);
    assert!(runtime.pending_resize_observation.is_none());
    assert!(!runtime.terminal_reset_pending);
    assert!(runtime.resize_history_row_delta.is_none());
    assert!(matches!(
        runtime.transcript_commit_state,
        TranscriptCommitState::Invalid
    ));
}

#[test]
fn full_transcript_recovery_starts_at_closest_visible_predecessor() {
    let provenance = [
        LineProvenance::Entry {
            entry_id: 10,
            entry_class: TranscriptEntryClass::UnknownRaw,
            projection_part: ProjectionPart::Body,
        },
        LineProvenance::Entry {
            entry_id: 10,
            entry_class: TranscriptEntryClass::UnknownRaw,
            projection_part: ProjectionPart::Body,
        },
        LineProvenance::BlockSeparator,
        LineProvenance::FoldedCommandOutput {
            entry_id: Some(14),
            stream: CommandOutputStream::Stdout,
        },
        LineProvenance::FoldedCommandOutput {
            entry_id: Some(14),
            stream: CommandOutputStream::Stdout,
        },
        LineProvenance::Entry {
            entry_id: 22,
            entry_class: TranscriptEntryClass::AssistantTurn,
            projection_part: ProjectionPart::Body,
        },
    ];

    assert_eq!(
        full_transcript_recovery_predecessor_start_line(&provenance, 18),
        Some(3)
    );
    assert_eq!(
        full_transcript_recovery_predecessor_start_line(&provenance, 10),
        Some(0)
    );
    assert_eq!(full_transcript_recovery_predecessor_start_line(&provenance, 9), None);
}

#[test]
fn full_transcript_recovery_clears_and_replays_from_the_opening_fallback() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };
    runtime.append_raw_transcript_entry(b"old\n");
    runtime.append_raw_transcript_entry(b"anchor\n");
    runtime.append_raw_transcript_entry(b"tail\n");
    assert!(runtime.set_transcript_presentation_depth(TranscriptDepth::Full));
    runtime.full_transcript_content_revision = runtime.full_transcript_content_revision.wrapping_add(1);

    let recovery = runtime
        .prepare_restored_primary_transcript_recovery()
        .expect("recovery preparation")
        .expect("opening fallback");

    assert!(recovery.starts_with(b"\x1b[0m\x1b[2J\x1b[H"));
    assert!(recovery.windows(4).any(|window| window == b"tail"));
}

#[test]
fn exact_full_transcript_restore_reuses_primary_and_requests_footer_only() {
    let mut runtime = TranscriptRuntime {
        transcript_band_dirty: true,
        ..TranscriptRuntime::default()
    };
    runtime.render_requests.request(Reason::Transcript);

    runtime.retain_restored_primary_transcript();

    assert!(!runtime.transcript_band_dirty);
    assert!(!runtime.render_requests.has_reason(Reason::Transcript));
    assert!(runtime.render_requests.has_reason(Reason::Footer));
}

#[test]
fn full_transcript_depth_changes_preserve_tail_and_history_viewport_intent() {
    let review_measurement = ProjectionMeasurement {
        total_rows: 13,
        anchor_row: None,
        item_rows: vec![
            full_transcript_screen::ProjectionItemRow { entry_id: 10, row: 0 },
            full_transcript_screen::ProjectionItemRow { entry_id: 20, row: 6 },
        ],
    };
    let full_measurement = ProjectionMeasurement {
        total_rows: 30,
        anchor_row: None,
        item_rows: vec![
            full_transcript_screen::ProjectionItemRow { entry_id: 10, row: 0 },
            full_transcript_screen::ProjectionItemRow { entry_id: 20, row: 12 },
            full_transcript_screen::ProjectionItemRow { entry_id: 30, row: 24 },
        ],
    };

    let mut tail = TranscriptRuntime::default();
    tail.set_transcript_presentation_depth(TranscriptDepth::Full);
    assert_eq!(
        ProjectionViewportSelector {
            viewport: &mut tail.full_transcript_viewport
        }
        .select_offset(&review_measurement, 5),
        8
    );
    tail.set_transcript_presentation_depth(TranscriptDepth::Full);
    assert_eq!(
        ProjectionViewportSelector {
            viewport: &mut tail.full_transcript_viewport
        }
        .select_offset(&full_measurement, 5),
        25
    );
    assert!(tail.full_transcript_viewport.follow_tail);

    let mut history = TranscriptRuntime::default();
    history.set_transcript_presentation_depth(TranscriptDepth::Full);
    ProjectionViewportSelector {
        viewport: &mut history.full_transcript_viewport,
    }
    .select_offset(&review_measurement, 5);
    history.full_transcript_viewport = FullTranscriptViewportSnapshot::from_state(
        history
            .full_transcript_viewport
            .into_state()
            .scroll(trogonai_harness_output::ScrollDirection::Up, 2),
    );
    assert_eq!(
        ProjectionViewportSelector {
            viewport: &mut history.full_transcript_viewport
        }
        .select_offset(&review_measurement, 5),
        6
    );
    history.set_transcript_presentation_depth(TranscriptDepth::Full);
    assert_eq!(
        ProjectionViewportSelector {
            viewport: &mut history.full_transcript_viewport
        }
        .select_offset(&full_measurement, 5),
        12
    );
    assert!(!history.full_transcript_viewport.follow_tail);
}

#[test]
fn full_transcript_surface_paint_uses_the_selected_bounded_window() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(8, 40, 4),
        resize_history_row_delta: Some(22),
        ..TranscriptRuntime::default()
    };
    runtime.full_transcript_viewport.scroll_rows = 3;
    runtime.full_transcript_viewport.follow_tail = false;
    let mut projection = Projection::default();
    projection.push_static(b"row-0\nrow-1\nrow-2\nrow-3\nrow-4\nrow-5\nrow-6\nrow-7\n".to_vec());

    let paint = block_on(runtime.prepare_full_transcript_surface_paint(
        &mut projection,
        None,
        None,
        FrameRect { top: 1, bottom: 4 },
    ))
    .expect("full transcript paint");

    assert!(paint.source.bytes.windows(5).any(|part| part == b"row-3"));
    assert!(!paint.source.bytes.windows(5).any(|part| part == b"row-0"));
    assert_eq!(paint.prepared.selection.start_line, 0);
    assert_eq!(runtime.resize_history_row_delta, Some(22));
}

#[test]
fn interrupted_full_transcript_surface_paint_preserves_viewport_state() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(8, 40, 4),
        ..TranscriptRuntime::default()
    };
    runtime.full_transcript_viewport.scroll_rows = 3;
    runtime.full_transcript_viewport.follow_tail = false;
    let before = runtime.full_transcript_viewport;
    let mut projection = Projection::default();
    projection.push_static(b"row\n".repeat(5_000));
    let mut checkpoint = BuildCheckpoint::init(|| true);

    let result = block_on(runtime.prepare_full_transcript_surface_paint_interruptible(
        &mut projection,
        None,
        None,
        FrameRect { top: 1, bottom: 4 },
        Some(&mut checkpoint),
    ));

    assert!(matches!(
        result,
        Err(ProjectionRenderError::Projection(
            full_transcript_screen::ProjectionError::InputPending(_)
        ))
    ));
    assert_eq!(runtime.full_transcript_viewport, before);
}

#[test]
fn resize_projection_matches_a_committed_flow_prefix_and_rejects_other_epochs() {
    let runtime = TranscriptRuntime {
        transcript_commit_state: TranscriptCommitState::Stable(CommittedTranscriptAnchor {
            selection: test_selection(0),
            visual_offset: 7,
            history_visual_offset: 5,
            total_visual_rows: 12,
            flow: b"committed".to_vec(),
            flow_materialized: true,
            cursor_row: 4,
            cursor_col: 1,
            occupied_last_row: 4,
            occupied_last_row_blank: false,
            layout_id: 9,
            measured_history_origin: None,
            row_provenance: Vec::new(),
            normal_buffer_recovery_pending: true,
            history_catchup_pending: false,
        }),
        ..TranscriptRuntime::default()
    };

    assert_eq!(
        runtime.measured_resize_projection_for_flow(b"committed tail"),
        Some(MeasuredResizeProjection::Stable)
    );
    assert_eq!(runtime.measured_resize_projection_for_flow(b"different"), None);
    let stable = runtime
        .stable_transcript_projection_for_flow(b"committed tail")
        .expect("the appended flow keeps the committed prefix");
    assert_eq!(stable.visual_offset, 5);
    assert!(!stable.flow_unchanged);
}

#[test]
fn recovering_resize_projection_uses_the_accepted_offset_and_attempt_width() {
    let mut runtime = TranscriptRuntime {
        transcript_commit_state: TranscriptCommitState::Recovering(TranscriptRecoveryReceipt {
            accepted_visual_offset: 6,
            accepted_history_visual_offset: 0,
            attempt_visual_offset: 0,
            attempt_total_visual_rows: 0,
            materialized_visual_offset: 0,
            materialized_visual_rows: 0,
            materialized_flow_len: None,
            remaining_resize_reflow_rows: 0,
            remaining_semantic_rows: 0,
            remaining_semantic_progress_rows: 0,
            remaining_unplanned_scroll_rows: 0,
            attempt_cols: 20,
            attempt_resize_history_row_delta: None,
            attempt_resize_history_committed: false,
            projection_rebase_pending: false,
            tracks_semantic_progress: false,
            flow: b"recovery".to_vec(),
            flow_owned: true,
            presentation_resume_bytes: Vec::new(),
            presentation_pending_wrap: false,
            presentation_valid: false,
            cursor_row: 1,
            cursor_col: 1,
            document_append_committed: false,
            measured_history_origin: None,
            row_provenance: Vec::new(),
            normal_buffer_recovery_pending: false,
        }),
        ..TranscriptRuntime::default()
    };

    assert_eq!(
        runtime.measured_resize_projection_for_flow(b"recovery appended"),
        Some(MeasuredResizeProjection::Recovering {
            accepted_visual_offset: 6,
            source_cols: 20,
        })
    );
    assert_eq!(runtime.measured_resize_projection_for_flow(b"other"), None);

    let TranscriptCommitState::Recovering(receipt) = &mut runtime.transcript_commit_state else {
        unreachable!("the test installed recovery state");
    };
    receipt.attempt_cols = 0;
    assert_eq!(runtime.measured_resize_projection_for_flow(b"recovery"), None);
}

#[allow(dead_code)]
fn resolve_visible_line_for_test<'a>(line: VisibleTranscriptLine<'a>, buf: TranscriptBuffer<'a>) -> &'a [u8] {
    match line {
        VisibleTranscriptLine::Transcript { line_ref } => line_ref.resolve(buf),
        VisibleTranscriptLine::FoldedLine { text, .. } => text,
    }
}

fn test_selection(start_line: usize) -> ViewportSelection {
    ViewportSelection {
        top_row: 1,
        bottom_row: 4,
        start_line,
        partial_skip_rows: 0,
        line_count: 16,
        last_visible_row: 4,
        last_visible_row_blank: false,
        tail_kind: None,
        replaceable_start_row: 0,
        split_active: false,
        split_prefix_lines: 0,
        split_suffix_start_line: 0,
    }
}

fn transcript_test_layout(cols: u16, rows: u16, content_bottom: u16) -> Layout {
    Layout::from_geometry(
        rows,
        cols,
        content_bottom,
        content_bottom + 1,
        content_bottom + 2,
        content_bottom + 3,
        rows,
    )
}

fn make_long_paste_prompt(line_count: usize) -> String {
    let mut out = String::from("LONG_PASTE_FIRST_MARKER\n");
    for index in 0..line_count {
        out.push_str(&format!("long-paste-line-{index}\n"));
    }
    out.push_str("LONG_PASTE_LAST_MARKER\n");
    out
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

fn byte_position(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("expected bytes")
}

fn test_source(bytes: &[u8], cols: u16) -> TranscriptPreparationSource {
    TranscriptPreparationSource {
        bytes: bytes.to_vec(),
        folded_summary_indices: Vec::new(),
        line_provenance: Vec::new(),
        publication_entries: Vec::new(),
        publication_owned_end: 0,
        preview: TranscriptFlowPreview {
            natural_visual_rows: 4,
            ..TranscriptFlowPreview::default()
        },
        tail_kind: None,
        tracked_entry_id: None,
        tracked_entry_start_line: None,
        replaceable_last_line: false,
        replaceable_start: 0,
        replaceable_row: 1,
        welcome_cut_line: None,
        welcome_boundary: None,
        columns: cols,
        recorded_entries_authoritative: false,
        cache_origin_untrimmed: false,
        hard_line_starts: Vec::new(),
        hard_lines_end_with_newline: false,
        transcript_visible_lines: Vec::new(),
        transcript_line_visual_rows: Vec::new(),
        transcript_visual_row_offsets: Vec::new(),
        finality: Candidates::default(),
    }
}

/// Builds a test source carrying one folded command-output summary index.
#[allow(dead_code)]
fn test_folded_source(bytes: &[u8], cols: u16, summary_transcript_index: usize) -> TranscriptPreparationSource {
    let mut source = test_source(bytes, cols);
    source.folded_summary_indices = vec![summary_transcript_index];
    source
}

/// Builds a test source whose last line is replaceable from `replaceable_start`.
#[allow(dead_code)]
fn test_source_with_replaceable_tail(bytes: &[u8], cols: u16, replaceable_start: usize) -> TranscriptPreparationSource {
    let mut source = test_source(bytes, cols);
    source.replaceable_last_line = true;
    source.replaceable_start = replaceable_start;
    source
}

fn prepare_test_source_for_current_area(
    runtime: &TranscriptRuntime,
    source: &TranscriptPreparationSource,
) -> PreparedTranscriptSurfacePaint {
    runtime.prepare_transcript_surface_paint_from_source_for_area(
        source,
        FrameRect {
            top: runtime.viewport.owned_top_row,
            bottom: runtime.layout.content_bottom(),
        },
    )
}

fn test_paint_plan(runtime: &TranscriptRuntime, selection: ViewportSelection) -> PaintPlan {
    let footer_top = runtime.layout.content_bottom() + 1;
    let rows = runtime.layout.rows();
    PaintPlan {
        layout: runtime.layout,
        viewport: selection,
        footer: FooterRows {
            top: footer_top,
            top_divider: footer_top,
            banner: footer_top,
            banner_active: false,
            banner_rows: 0,
            input_base: (footer_top + 1).min(rows),
            picker_divider: (footer_top + 2).min(rows),
            picker_start: rows,
            bottom_divider: (footer_top + 2).min(rows),
            hint: rows,
            total_rows: rows - footer_top + 1,
            composer_top_chrome_rows: 1,
        },
        activity: ActivityPlacement::None,
        preserved_band: if runtime.viewport.owned_top_row > 1 {
            FrameBand {
                top: 1,
                bottom: runtime.viewport.owned_top_row - 1,
                owner: CellOwner::PreservedShell,
            }
        } else {
            FrameBand::empty(CellOwner::PreservedShell)
        },
        transcript_band: FrameBand {
            top: runtime.viewport.owned_top_row,
            bottom: runtime.layout.content_bottom(),
            owner: CellOwner::Transcript,
        },
        blank_band: FrameBand::empty(CellOwner::Gap),
        activity_band: FrameBand::empty(CellOwner::Activity),
        footer_gap_band: FrameBand::empty(CellOwner::Gap),
        footer_band: FrameBand {
            top: footer_top,
            bottom: rows,
            owner: CellOwner::Footer,
        },
        invalidation: FrameInvalidationSet::empty(),
        footer_clean_allowed: true,
        synchronized_update: true,
        cursor_target: Some(FrameCursorTarget {
            row: selection.bottom_row,
            col: 1,
            visible: true,
        }),
        footer_reservation_source: FooterReservationSource::None,
        bottom_reserved_rows: 0,
        preserve_scrollback: true,
        reset_terminal: false,
    }
}

#[allow(clippy::too_many_arguments)]
fn install_stable_anchor_with_origin_for_test(
    runtime: &mut TranscriptRuntime,
    flow: &[u8],
    selection: ViewportSelection,
    visual_offset: u32,
    cursor_row: u16,
    cursor_col: u16,
    layout_id: u64,
    measured_history_origin: Option<MeasuredHistoryOrigin>,
) {
    let owned_top_row = runtime.viewport.owned_top_row;
    let rows = runtime.layout.rows();
    let content_bottom = runtime.layout.content_bottom();
    let mut transition = TranscriptTransition {
        scroll_plan: FrameScrollPlan::none(rows, owned_top_row),
        document_append: FrameDocumentAppend::default(),
        history_settle_pending: false,
        document_append_bytes: Vec::new(),
        resize_reflow_rows: 0,
        semantic_rows: 0,
        semantic_progress_rows: 0,
        recovery_rebase: false,
        recovery_progress_compatible: false,
        recovery_tracks_semantic_progress: false,
        recovery_projection_deferred: false,
        body_disposition: TranscriptBodyDisposition::Paint,
        target_flow: flow.to_vec(),
        target_flow_owned: true,
        presentation_resume_bytes: Vec::new(),
        presentation_pending_wrap: false,
        presentation_valid: false,
        target_cache: flow.to_vec(),
        target_cache_unchanged: false,
        target_cache_origin_untrimmed: runtime.store.transcript_cache_origin_untrimmed,
        folded_summary_indices: Vec::new(),
        target_layout: CommittedLayoutSnapshot {
            layout_id,
            owned_top: owned_top_row,
            owned_band: FrameRect {
                top: owned_top_row,
                bottom: rows,
            },
            body_area: FrameRect {
                top: owned_top_row,
                bottom: content_bottom,
            },
            transcript_area: FrameRect {
                top: owned_top_row,
                bottom: content_bottom,
            },
            footer_area: FrameRect {
                top: content_bottom + 1,
                bottom: rows,
            },
            activity_row: None,
            activity_rows: 0,
            tool_activity_row: None,
            solved_frame_height: rows - owned_top_row + 1,
            terminal_rows: rows,
            terminal_cols: runtime.layout.cols(),
        },
        selection,
        visual_offset,
        history_visual_offset: visual_offset,
        source_endpoint_visual_offset: 0,
        total_visual_rows: visual_offset + 64,
        materialized: MaterializedEndpoint::default(),
        materialized_without_append: MaterializedEndpoint::default(),
        cursor_row,
        cursor_col,
        replaceable_last_line: false,
        replaceable_start: 0,
        replaceable_row: cursor_row,
        trace_transcript_frame: false,
        trace_visible_rows: selection.bottom_row - selection.top_row + 1,
        measured_history_origin,
        row_provenance: Vec::new(),
        retention_identity: RetentionIdentity::default(),
        normal_buffer_recovery_pending: false,
        history_catchup_pending: false,
        consumed: false,
    };
    let result = FrameCommitResult {
        bytes_written: 0,
        changed_cells: 0,
        full_repaint: false,
        terminal_scroll_rows_committed: 0,
        scroll_commit_receipt: None,
        scroll_attribution: FrameScrollAttribution::default(),
        document_append_committed: false,
        committed_cursor_row: cursor_row,
        committed_cursor_col: cursor_col,
        committed_cursor_visible: true,
        shadow_state: crate::terminal_diff::ShadowCommitState::Committed,
        next_invalidation: FrameInvalidationSet::empty(),
    };
    runtime.consume_transcript_transition(&mut transition, result);
}

fn install_stable_anchor_for_test(
    runtime: &mut TranscriptRuntime,
    flow: &[u8],
    selection: ViewportSelection,
    visual_offset: u32,
    cursor_row: u16,
    cursor_col: u16,
    layout_id: u64,
) {
    install_stable_anchor_with_origin_for_test(
        runtime,
        flow,
        selection,
        visual_offset,
        cursor_row,
        cursor_col,
        layout_id,
        None,
    );
}

#[allow(dead_code)]
fn resolve_and_seal_transcript_transition_for_test(
    runtime: &mut TranscriptRuntime,
    source: &TranscriptPreparationSource,
    prepared: &mut PreparedTranscriptSurfacePaint,
    target_layout: CommittedLayoutSnapshot,
    plan: &mut PaintPlan,
    scroll_plan: FrameScrollPlan,
) -> Result<TranscriptTransition, TranscriptRuntimeError> {
    let scroll_facts = runtime.prepare_transcript_scroll_facts_for_frame(source, prepared, false, false)?;
    let destructive_invalidation =
        transcript_area_has_destructive_invalidation(runtime.committed_frame_layout.transcript_area, plan.invalidation);
    let resolved = runtime.resolve_transcript_transition_target_for_frame(
        source,
        prepared,
        target_layout,
        scroll_plan,
        scroll_facts,
        TranscriptTargetConditions {
            destructive_invalidation,
            activity_overlay_active: matches!(plan.activity, ActivityPlacement::OverlayEntry(_)),
        },
    )?;
    resolved.apply_to_paint_plan(plan);
    runtime.seal_transcript_transition(source, prepared, plan, resolved)
}

/// Commits a fully-accepted prepared paint, as most harness callers do
/// once they only care about the resulting stable projection.
#[allow(dead_code)]
fn commit_prepared_for_test(
    runtime: &mut TranscriptRuntime,
    source: &TranscriptPreparationSource,
    prepared: &mut PreparedTranscriptSurfacePaint,
) -> Result<(), TranscriptRuntimeError> {
    let facts = runtime.plan_transcript_scroll(prepared);
    let scroll_plan = frame_scroll_plan::merge(
        runtime.layout.rows(),
        runtime.viewport.owned_top_row,
        0,
        u32::from(facts.planned_rows),
    );
    let mut plan = test_paint_plan(runtime, prepared.selection);
    let mut transition = resolve_and_seal_transcript_transition_for_test(
        runtime,
        source,
        prepared,
        CommittedLayoutSnapshot::from_paint_plan(plan),
        &mut plan,
        scroll_plan,
    )?;
    let result = FrameCommitResult {
        bytes_written: 1,
        changed_cells: 1,
        full_repaint: true,
        terminal_scroll_rows_committed: scroll_plan.terminal_scroll_rows,
        scroll_commit_receipt: None,
        scroll_attribution: FrameScrollAttribution::default(),
        document_append_committed: !transition.document_append.is_empty(),
        committed_cursor_row: transition.cursor_row,
        committed_cursor_col: transition.cursor_col,
        committed_cursor_visible: true,
        shadow_state: crate::terminal_diff::ShadowCommitState::Committed,
        next_invalidation: FrameInvalidationSet::empty(),
    };
    runtime.consume_transcript_transition(&mut transition, result);
    Ok(())
}

/// Commits a prepared paint as only a partial terminal write, as the
/// harness does to exercise the materialized-endpoint recovery path.
#[allow(dead_code)]
fn commit_prepared_partially_for_test(
    runtime: &mut TranscriptRuntime,
    source: &TranscriptPreparationSource,
    prepared: &mut PreparedTranscriptSurfacePaint,
) -> Result<(), TranscriptRuntimeError> {
    let facts = runtime.plan_transcript_scroll(prepared);
    let scroll_plan = frame_scroll_plan::merge(
        runtime.layout.rows(),
        runtime.viewport.owned_top_row,
        0,
        u32::from(facts.planned_rows),
    );
    let mut plan = test_paint_plan(runtime, prepared.selection);
    let mut transition = resolve_and_seal_transcript_transition_for_test(
        runtime,
        source,
        prepared,
        CommittedLayoutSnapshot::from_paint_plan(plan),
        &mut plan,
        scroll_plan,
    )?;
    let result = FrameCommitResult {
        bytes_written: 1,
        changed_cells: 1,
        full_repaint: true,
        terminal_scroll_rows_committed: 0,
        scroll_commit_receipt: None,
        scroll_attribution: FrameScrollAttribution::default(),
        document_append_committed: false,
        committed_cursor_row: transition.materialized.cursor_row,
        committed_cursor_col: transition.materialized.cursor_col,
        committed_cursor_visible: true,
        shadow_state: crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
        next_invalidation: FrameInvalidationSet::empty(),
    };
    runtime.consume_transcript_transition(&mut transition, result);
    Ok(())
}

/// Drives the shared production transition path with an exact terminal
/// acceptance count. Recovery, rebase, and finality tests differ mainly in
/// this receipt; keeping it configurable avoids hand-building transitions.
fn commit_prepared_accepting_for_test(
    runtime: &mut TranscriptRuntime,
    source: &TranscriptPreparationSource,
    prepared: &mut PreparedTranscriptSurfacePaint,
    accepted_scroll_rows: u16,
    shadow_state: crate::terminal_diff::ShadowCommitState,
) -> Result<TranscriptTransition, TranscriptRuntimeError> {
    let facts = runtime.plan_transcript_scroll(prepared);
    let scroll_plan = frame_scroll_plan::merge(
        runtime.layout.rows(),
        runtime.viewport.owned_top_row,
        0,
        u32::from(facts.planned_rows),
    );
    let mut plan = test_paint_plan(runtime, prepared.selection);
    let mut transition = resolve_and_seal_transcript_transition_for_test(
        runtime,
        source,
        prepared,
        CommittedLayoutSnapshot::from_paint_plan(plan),
        &mut plan,
        scroll_plan,
    )?;
    let shadow = Grid::new(runtime.layout.cols(), runtime.layout.rows()).expect("valid transition fixture grid");
    let mut surface = FrameSurface::from_shadow(plan, &shadow).expect("valid transition fixture surface");
    runtime.paint_prepared_transcript_into_surface(&mut surface, prepared)?;
    let result = FrameCommitResult {
        bytes_written: 1,
        changed_cells: 1,
        full_repaint: true,
        terminal_scroll_rows_committed: accepted_scroll_rows.min(
            scroll_plan
                .preserved_release_rows
                .saturating_add(scroll_plan.terminal_scroll_rows),
        ),
        scroll_commit_receipt: None,
        scroll_attribution: FrameScrollAttribution::default(),
        document_append_committed: accepted_scroll_rows
            >= scroll_plan
                .preserved_release_rows
                .saturating_add(scroll_plan.terminal_scroll_rows),
        committed_cursor_row: transition.cursor_row,
        committed_cursor_col: transition.cursor_col,
        committed_cursor_visible: true,
        shadow_state,
        next_invalidation: FrameInvalidationSet::empty(),
    };
    runtime.consume_frame_scroll_commit(scroll_plan, result, Some(&mut transition));
    Ok(transition)
}

fn enter_resize_reflow_recovery_for_test(
    runtime: &mut TranscriptRuntime,
    accepted_scroll_rows: u16,
    shadow_state: crate::terminal_diff::ShadowCommitState,
) -> Result<CommittedLayoutSnapshot, TranscriptRuntimeError> {
    let flow = b"stable\nbase\n";
    install_stable_anchor_for_test(
        runtime,
        flow,
        ViewportSelection {
            top_row: 1,
            bottom_row: 4,
            last_visible_row: 4,
            ..test_selection(0)
        },
        0,
        4,
        1,
        46,
    );
    let mut shadow = Grid::new(runtime.layout.cols(), runtime.layout.rows()).expect("valid resize grid");
    shadow
        .feed(b"\x1b[1;20Hx\x1b[8;1H")
        .expect("seed resize reflow geometry");

    runtime.viewport.viewport_clear_pending = true;
    runtime.layout = transcript_test_layout(10, 8, 2);
    let source = test_source(flow, runtime.layout.cols());
    let mut prepared = prepare_test_source_for_current_area(runtime, &source);
    let facts = runtime.plan_transcript_scroll_for_frame_with_shadow_grid(&prepared, false, false, &shadow);
    assert_eq!((facts.resize_reflow_rows, facts.semantic_rows), (2, 0));
    assert!(accepted_scroll_rows < facts.planned_rows);

    let scroll_plan = frame_scroll_plan::merge(
        runtime.layout.rows(),
        runtime.viewport.owned_top_row,
        0,
        u32::from(facts.planned_rows),
    );
    let mut plan = test_paint_plan(runtime, prepared.selection);
    let target_layout = CommittedLayoutSnapshot::from_paint_plan(plan);
    let destructive_invalidation =
        transcript_area_has_destructive_invalidation(runtime.committed_frame_layout.transcript_area, plan.invalidation);
    let resolved = runtime.resolve_transcript_transition_target_for_frame(
        &source,
        &mut prepared,
        target_layout,
        scroll_plan,
        facts,
        TranscriptTargetConditions {
            destructive_invalidation,
            activity_overlay_active: false,
        },
    )?;
    resolved.apply_to_paint_plan(&mut plan);
    let mut transition = runtime.seal_transcript_transition(&source, &prepared, &plan, resolved)?;
    assert!(transition.document_append.is_empty());
    let result = FrameCommitResult {
        bytes_written: 1,
        changed_cells: 1,
        full_repaint: true,
        terminal_scroll_rows_committed: accepted_scroll_rows,
        scroll_commit_receipt: None,
        scroll_attribution: FrameScrollAttribution::default(),
        document_append_committed: false,
        committed_cursor_row: 2,
        committed_cursor_col: 1,
        committed_cursor_visible: true,
        shadow_state,
        next_invalidation: FrameInvalidationSet::empty(),
    };
    runtime.consume_frame_scroll_commit(scroll_plan, result, Some(&mut transition));

    let recovery = runtime.transcript_commit_diagnostic();
    assert_eq!(recovery.state, TranscriptCommitDiagnosticState::Recovering);
    assert_eq!(recovery.visual_offset, facts.target_visual_offset);
    assert_eq!(
        recovery.remaining_inline_rows,
        u32::from(facts.planned_rows - accepted_scroll_rows)
    );
    Ok(target_layout)
}

fn enter_semantic_recovery_for_test(
    runtime: &mut TranscriptRuntime,
    flow: &[u8],
    attempt_content_bottom: u16,
    accepted_rows: u16,
) -> Result<u32, TranscriptRuntimeError> {
    let source = test_source(flow, runtime.layout.cols());
    let prepared = prepare_test_source_for_current_area(runtime, &source);
    assert_eq!(
        (prepared.selection.start_line, prepared.selection.partial_skip_rows),
        (0, 0)
    );
    install_stable_anchor_for_test(
        runtime,
        flow,
        prepared.selection,
        0,
        prepared.cursor.row,
        prepared.cursor.col,
        91,
    );
    runtime.layout = transcript_test_layout(runtime.layout.cols(), runtime.layout.rows(), attempt_content_bottom);
    let source = test_source(flow, runtime.layout.cols());
    let mut prepared = prepare_test_source_for_current_area(runtime, &source);
    let facts = runtime.plan_transcript_scroll(&prepared);
    assert!(facts.semantic_rows > u32::from(accepted_rows));
    commit_prepared_accepting_for_test(
        runtime,
        &source,
        &mut prepared,
        accepted_rows,
        crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
    )?;
    assert_eq!(
        runtime.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Recovering
    );
    Ok(facts.target_visual_offset)
}

fn consume_recovery_attempt_for_test(
    runtime: &mut TranscriptRuntime,
    flow: &[u8],
    accepted_rows: u16,
    shadow_state: crate::terminal_diff::ShadowCommitState,
) -> Result<(TranscriptScrollFacts, u32), TranscriptRuntimeError> {
    let source = test_source(flow, runtime.layout.cols());
    let mut prepared = prepare_test_source_for_current_area(runtime, &source);
    let facts = runtime.plan_transcript_scroll(&prepared);
    let transition = commit_prepared_accepting_for_test(runtime, &source, &mut prepared, accepted_rows, shadow_state)?;
    Ok((facts, transition.visual_offset))
}

/// Sums per-line visual rows, as the harness does to check a prepared
/// paint's total against a source it built independently.
#[allow(dead_code)]
fn total_visual_rows_for_test(line_rows: &[u16]) -> u32 {
    line_rows.iter().map(|&rows| u32::from(rows)).sum()
}

fn folded_growth_prepared_for_test(
    runtime: &TranscriptRuntime,
    source: &TranscriptPreparationSource,
    folded_rows: usize,
) -> PreparedTranscriptSurfacePaint {
    let mut prepared = prepare_test_source_for_current_area(runtime, source);
    let transcript_lines: Vec<_> = prepared.visible_lines.into_iter().skip(1).collect();
    let split = transcript_lines.len() / 2;
    prepared.visible_lines = transcript_lines[..split]
        .iter()
        .cloned()
        .chain((0..folded_rows).map(|index| PreparedVisibleLine::Folded {
            text: format!("fold{index}").into_bytes(),
            stream: crate::transcript_blocks::CommandOutputStream::Stdout,
        }))
        .chain(transcript_lines[split..].iter().cloned())
        .collect();
    prepared.line_visual_rows = vec![1; prepared.visible_lines.len()];
    prepared.source_visual_row_offsets = (0..=prepared.visible_lines.len() as u32).collect();
    prepared.total_lines = prepared.visible_lines.len();
    prepared.selection.start_line = prepared.visible_lines.len().saturating_sub(usize::from(
        runtime.layout.content_bottom() - runtime.viewport.owned_top_row + 1,
    ));
    prepared.selection.partial_skip_rows = 0;
    prepared.selection.line_count = prepared.visible_lines.len();
    prepared
}

fn set_prepared_visual_offset_for_test(prepared: &mut PreparedTranscriptSurfacePaint, target: u32) {
    let mut remaining = target;
    let mut line_index = 0;
    while line_index < prepared.line_visual_rows.len() && remaining >= u32::from(prepared.line_visual_rows[line_index])
    {
        remaining -= u32::from(prepared.line_visual_rows[line_index]);
        line_index += 1;
    }
    assert!(line_index < prepared.line_visual_rows.len());
    prepared.selection.start_line = line_index;
    prepared.selection.partial_skip_rows = u16::try_from(remaining).expect("partial row offset fits u16");
    prepared.selection.line_count = prepared.line_visual_rows.len();
}

#[test]
fn unchanged_transcript_keeps_stable_projection_during_footer_reflow() {
    let flow = b"line 00\nline 01\nline 02\nline 03\nline 04\nline 05\n";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(60, 12, 8),
        ..TranscriptRuntime::default()
    };

    let source = test_source(flow, runtime.layout.cols());
    let compact =
        runtime.prepare_transcript_surface_paint_from_source_for_frame(&source, FrameRect { top: 1, bottom: 4 }, false);
    assert_eq!(compact.selection.start_line, 2);
    let source_cols = runtime.layout.cols();
    install_stable_anchor_with_origin_for_test(
        &mut runtime,
        flow,
        compact.selection,
        compact.source_visual_offset(),
        compact.cursor.row,
        compact.cursor.col,
        800,
        Some(MeasuredHistoryOrigin {
            source_cols,
            source_visual_offset: compact.source_visual_offset(),
            endpoint: None,
        }),
    );

    let expanded =
        runtime.prepare_transcript_surface_paint_from_source_for_frame(&source, FrameRect { top: 1, bottom: 6 }, true);

    assert_eq!(compact.selection.start_line, expanded.selection.start_line);
    assert_eq!(compact.selection.last_visible_row, expanded.selection.last_visible_row);
}

#[test]
fn structured_user_turn_source_keeps_full_prompt_beyond_byte_cache_cap() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(80, 18, 14),
        ..TranscriptRuntime::default()
    };
    runtime.store.max_transcript_bytes = 256;

    let prompt = make_long_paste_prompt(512);
    assert!(prompt.len() > runtime.store.max_transcript_bytes);
    runtime.append_user_turn_owned(UserTurn::new(prompt));
    let assistant_id = runtime.append_assistant_turn_entry();
    runtime
        .lookup_assistant_segments(assistant_id)
        .expect("assistant entry")
        .text
        .extend_from_slice(b"assistant after long prompt\n");

    let source = runtime.prepare_transcript_source(None);

    assert!(source.bytes.len() > runtime.store.max_transcript_bytes);
    assert!(contains_bytes(&source.bytes, b"LONG_PASTE_FIRST_MARKER"));
    assert!(contains_bytes(&source.bytes, b"LONG_PASTE_LAST_MARKER"));
    assert!(contains_bytes(&source.bytes, b"assistant after long prompt"));
}

#[test]
fn large_current_user_turn_survives_assistant_retention_pass() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(80, 18, 14),
        ..TranscriptRuntime::default()
    };
    runtime.store.max_transcript_bytes = 256;
    runtime.store.max_retained_transcript_bytes = 128;

    let prompt = make_long_paste_prompt(64);
    let user_id = runtime.append_user_turn_owned(UserTurn::new(prompt));
    let assistant_id = runtime.append_assistant_turn_entry();
    runtime
        .lookup_assistant_segments(assistant_id)
        .expect("assistant entry")
        .text
        .extend_from_slice(b"assistant begins\n");

    assert_eq!(runtime.entries().len(), 2);
    assert_eq!(runtime.entries()[0].id(), user_id);
    assert_eq!(runtime.entries()[1].id(), assistant_id);

    let source = runtime.prepare_transcript_source(None);
    assert!(contains_bytes(&source.bytes, b"LONG_PASTE_FIRST_MARKER"));
    assert!(contains_bytes(&source.bytes, b"assistant begins"));
}

#[test]
fn finalize_transcript_transition_rejects_frame_inline_row_mismatch() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };

    let source = test_source(b"line\n", runtime.layout.cols());
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    assert_eq!(runtime.plan_transcript_scroll(&prepared).planned_rows, 0);

    let scroll_plan = frame_scroll_plan::merge(runtime.layout.rows(), runtime.viewport.owned_top_row, 0, 1);
    let plan = test_paint_plan(&runtime, prepared.selection);
    let target_layout = CommittedLayoutSnapshot::from_paint_plan(plan);

    assert!(matches!(
        runtime.finalize_transcript_transition_for_frame(
            &source,
            &mut prepared,
            target_layout,
            &plan,
            scroll_plan,
            TranscriptTransitionConditions::default(),
        ),
        Err(TranscriptRuntimeError::InvalidFrameScrollPlan)
    ));
}

#[test]
fn child_full_transcript_finalizer_consumes_one_complete_transition() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };
    assert!(runtime.set_transcript_presentation_depth(TranscriptDepth::Full));

    let source = test_source(b"child full transcript\n", runtime.layout.cols());
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    let facts = runtime.plan_transcript_scroll_for_frame(&prepared, false, false);
    let scroll_plan = frame_scroll_plan::merge(
        runtime.layout.rows(),
        runtime.viewport.owned_top_row,
        0,
        u32::from(facts.planned_rows),
    );
    let plan = test_paint_plan(&runtime, prepared.selection);
    let target_layout = CommittedLayoutSnapshot::from_paint_plan(plan);
    let mut transition = runtime
        .finalize_transcript_transition_for_frame(
            &source,
            &mut prepared,
            target_layout,
            &plan,
            scroll_plan,
            TranscriptTransitionConditions::default(),
        )
        .expect("scroll plan matches the planned rows");

    let result = FrameCommitResult {
        bytes_written: 1,
        changed_cells: 1,
        full_repaint: true,
        terminal_scroll_rows_committed: scroll_plan.terminal_scroll_rows,
        scroll_commit_receipt: None,
        scroll_attribution: FrameScrollAttribution::default(),
        document_append_committed: !transition.document_append.is_empty(),
        committed_cursor_row: transition.cursor_row,
        committed_cursor_col: transition.cursor_col,
        committed_cursor_visible: true,
        shadow_state: crate::terminal_diff::ShadowCommitState::Committed,
        next_invalidation: FrameInvalidationSet::empty(),
    };
    runtime.consume_frame_scroll_commit(scroll_plan, result, Some(&mut transition));

    assert_eq!(
        runtime.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Stable
    );
    assert_eq!(
        transition.target_layout.layout_id,
        runtime.committed_frame_layout.layout_id
    );
}

#[test]
fn finalized_transition_owns_append_suffix_and_commits_one_stable_anchor() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };
    install_stable_anchor_for_test(&mut runtime, b"old\n", test_selection(0), 0, 3, 1, 43);

    let source = test_source(b"old\nnew\n", runtime.layout.cols());
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    prepared.selection = test_selection(1);
    prepared.line_visual_rows = vec![1, 1];
    prepared.cursor.row = 4;
    prepared.cursor.col = 1;
    prepared.cursor.replaceable_row = 4;
    let scroll_plan = frame_scroll_plan::merge(runtime.layout.rows(), runtime.viewport.owned_top_row, 0, 1);
    let mut plan = test_paint_plan(&runtime, prepared.selection);
    let mut transition = resolve_and_seal_transcript_transition_for_test(
        &mut runtime,
        &source,
        &mut prepared,
        CommittedLayoutSnapshot::from_paint_plan(plan),
        &mut plan,
        scroll_plan,
    )
    .expect("append transition resolves");

    assert_eq!(transition.document_append.bytes, b"new\r\n");
    assert_eq!(transition.document_append.start_row, 3);
    assert_eq!(transition.document_append.start_col, 1);

    runtime.consume_transcript_transition(
        &mut transition,
        FrameCommitResult {
            bytes_written: 1,
            changed_cells: 1,
            full_repaint: false,
            terminal_scroll_rows_committed: 1,
            scroll_commit_receipt: None,
            scroll_attribution: FrameScrollAttribution::default(),
            document_append_committed: true,
            committed_cursor_row: 4,
            committed_cursor_col: 1,
            committed_cursor_visible: true,
            shadow_state: crate::terminal_diff::ShadowCommitState::Committed,
            next_invalidation: FrameInvalidationSet::empty(),
        },
    );

    let diagnostic = runtime.transcript_commit_diagnostic();
    assert_eq!(diagnostic.state, TranscriptCommitDiagnosticState::Stable);
    assert_eq!(diagnostic.stable_start_line, Some(1));
    assert_eq!(diagnostic.visual_offset, 1);
    assert!(runtime.stable_transcript_projection_for_flow(b"old\nnew\n").is_some());
    let TranscriptCommitState::Stable(stable) = &runtime.transcript_commit_state else {
        panic!("the committed source has one stable anchor");
    };
    assert_eq!((stable.cursor_row, stable.cursor_col), (4, 1));
}

#[test]
fn partial_transition_records_only_the_unaccepted_inline_debt() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };
    install_stable_anchor_for_test(&mut runtime, b"stable", test_selection(0), 0, 3, 1, 44);

    let source = test_source(b"stable", runtime.layout.cols());
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    prepared.selection = test_selection(5);
    prepared.line_visual_rows = vec![1; 16];
    prepared.cursor.row = 4;
    prepared.cursor.col = 1;
    prepared.cursor.replaceable_row = 4;
    let scroll_plan = frame_scroll_plan::merge(runtime.layout.rows(), runtime.viewport.owned_top_row, 0, 5);
    let mut plan = test_paint_plan(&runtime, prepared.selection);
    let mut transition = resolve_and_seal_transcript_transition_for_test(
        &mut runtime,
        &source,
        &mut prepared,
        CommittedLayoutSnapshot::from_paint_plan(plan),
        &mut plan,
        scroll_plan,
    )
    .expect("partial transition resolves");

    runtime.consume_transcript_transition(
        &mut transition,
        FrameCommitResult {
            bytes_written: 1,
            changed_cells: 1,
            full_repaint: false,
            terminal_scroll_rows_committed: 2,
            scroll_commit_receipt: None,
            scroll_attribution: FrameScrollAttribution::default(),
            document_append_committed: false,
            committed_cursor_row: 3,
            committed_cursor_col: 1,
            committed_cursor_visible: true,
            shadow_state: crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
            next_invalidation: FrameInvalidationSet::empty(),
        },
    );

    let diagnostic = runtime.transcript_commit_diagnostic();
    assert_eq!(diagnostic.state, TranscriptCommitDiagnosticState::Recovering);
    assert_eq!(diagnostic.visual_offset, 2);
    assert_eq!(diagnostic.remaining_inline_rows, 3);
    assert!(runtime.stable_transcript_projection_for_flow(b"stable").is_none());
}

#[test]
fn stable_transcript_planning_uses_visual_rows_and_partial_skips() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };
    install_stable_anchor_for_test(&mut runtime, b"stable", test_selection(0), 0, 3, 1, 41);

    let prepared = PreparedTranscriptSurfacePaint {
        bytes: b"stable".to_vec(),
        visible_lines: Vec::new(),
        line_visual_rows: vec![3, 4, 2, 1],
        line_provenance: Vec::new(),
        source_visual_row_offsets: Vec::new(),
        selected_visible_lines: Vec::new(),
        selected_line_visual_rows: Vec::new(),
        selected_line_provenance: Vec::new(),
        use_selected: false,
        selection: ViewportSelection {
            partial_skip_rows: 2,
            ..test_selection(1)
        },
        projection_area: FrameRect::default(),
        projection_visual_rows: None,
        projection_ends_with_newline: None,
        projection_cursor: None,
        projection_resume_bytes: Vec::new(),
        projection_resume_flow_offset: None,
        projection_resume_cursor_col: 1,
        projection_resume_pending_wrap: false,
        projection_start_flow_offset: None,
        total_lines: 4,
        transcript_ends_with_newline: false,
        bottom_reserved_rows: 0,
        tracked_entry_id: None,
        tracked_entry_row: None,
        replaceable_last_line: false,
        replaceable_start: 0,
        replaceable_row: 1,
        trace_transcript_frame: false,
        trace_visible_rows: 0,
        measured_history_origin: None,
        measured_history_origin_consumed: false,
        measured_resize_target_provenance: MeasuredResizeTargetProvenance::None,
        finality_candidates: Candidates::default(),
        row_provenance: Vec::new(),
        cursor: ViewportCursor {
            row: 1,
            col: 1,
            replaceable_row: 0,
        },
    };

    let facts = runtime.plan_transcript_scroll(&prepared);
    assert!(facts.source_compatible);
    assert_eq!(facts.target_visual_offset, 5);
    assert_eq!(facts.semantic_rows, 5);
    assert_eq!(facts.planned_rows, 5);
}

#[test]
fn oversized_compatible_growth_retains_exact_debt_and_materializes_each_projection() {
    let stable_flow = b"base\n";
    let filler_rows = usize::from(u16::MAX) - 1;
    let staged_tail = b"cap 0\ncap 1\ncap 2\ncap 3\ngap\ntail 0\ntail 1\ntail 2\ntail 3";
    let mut grown_flow = Vec::with_capacity(stable_flow.len() + filler_rows * 2 + staged_tail.len());
    grown_flow.extend_from_slice(stable_flow);
    for _ in 0..filler_rows {
        grown_flow.extend_from_slice(b"x\n");
    }
    grown_flow.extend_from_slice(staged_tail);

    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };
    install_stable_anchor_for_test(&mut runtime, stable_flow, test_selection(0), 0, 2, 1, 412);

    let source = test_source(&grown_flow, runtime.layout.cols());
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    let first_facts = runtime.plan_transcript_scroll(&prepared);
    assert!(first_facts.semantic_rows > u32::from(u16::MAX));
    assert_eq!(first_facts.semantic_rows, first_facts.target_visual_offset);
    assert_eq!(first_facts.planned_rows, u16::MAX);

    let first = commit_prepared_accepting_for_test(
        &mut runtime,
        &source,
        &mut prepared,
        u16::MAX,
        crate::terminal_diff::ShadowCommitState::Committed,
    )
    .expect("first capped projection commits");
    let first_flow_end = first
        .materialized
        .flow_len
        .expect("raw compatible growth has an exact endpoint");
    assert!(first_flow_end > stable_flow.len());
    assert!(first_flow_end < grown_flow.len());
    assert!(!first.document_append.is_empty());
    assert_eq!(first.visual_offset, u32::from(u16::MAX));

    let remaining = first_facts.semantic_rows - u32::from(u16::MAX);
    let diagnostic = runtime.transcript_commit_diagnostic();
    assert_eq!(diagnostic.state, TranscriptCommitDiagnosticState::Recovering);
    assert_eq!(diagnostic.remaining_inline_rows, remaining);
    assert_eq!(diagnostic.visual_offset, u32::from(u16::MAX));

    let retry_source = test_source(&grown_flow, runtime.layout.cols());
    let mut retry_prepared = prepare_test_source_for_current_area(&runtime, &retry_source);
    let retry_facts = runtime.plan_transcript_scroll(&retry_prepared);
    assert_eq!(retry_facts.semantic_rows, remaining);
    assert_eq!(
        retry_facts.planned_rows,
        u16::try_from(remaining).expect("tail projection fits")
    );
    let retry = commit_prepared_accepting_for_test(
        &mut runtime,
        &retry_source,
        &mut retry_prepared,
        retry_facts.planned_rows,
        crate::terminal_diff::ShadowCommitState::Committed,
    )
    .expect("tail projection commits");
    assert_eq!(retry.document_append.start_row, first.cursor_row);
    assert_eq!(retry.document_append.start_col, first.cursor_col);
    assert_eq!(retry.materialized.flow_len, Some(grown_flow.len()));
    assert_eq!(
        runtime.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Stable
    );
    let stable = runtime
        .stable_transcript_projection_for_flow(&grown_flow)
        .expect("complete compatible growth installs a stable anchor");
    assert_eq!(stable.visual_offset, first_facts.target_visual_offset);
    let TranscriptCommitState::Stable(anchor) = &runtime.transcript_commit_state else {
        panic!("complete compatible growth retains its committed cursor");
    };
    assert_eq!(
        (anchor.cursor_row, anchor.cursor_col),
        (retry.cursor_row, retry.cursor_col)
    );
}

#[test]
fn semantic_row_identity_remains_exact_beyond_u16() {
    let row_count = usize::from(u16::MAX) + 5;
    let mut flow = String::new();
    for index in 0..row_count {
        if index > 0 {
            flow.push('\n');
        }
        flow.push_str(&format!("semantic-row-{index}"));
    }

    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(80, 12, 8),
        ..TranscriptRuntime::default()
    };
    let source = test_source(flow.as_bytes(), runtime.layout.cols());
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);

    assert_eq!(prepared.source_visual_rows().len(), row_count);
    assert_eq!(
        total_visual_rows_for_test(prepared.source_visual_rows()),
        row_count as u32
    );
    assert_eq!(prepared.selection.start_line, row_count - 8);
    for index in [65_534, 65_535, 65_536, row_count - 1] {
        let marker = format!("semantic-row-{index}");
        assert_eq!(
            resolve_visible_line_for_test(
                prepared.source_visible_lines()[index],
                TranscriptBuffer { bytes: &prepared.bytes }
            ),
            marker.as_bytes()
        );
    }

    commit_prepared_for_test(&mut runtime, &source, &mut prepared).expect("oversized semantic source commits");
    let stable = runtime
        .stable_transcript_projection_for_flow(flow.as_bytes())
        .expect("oversized semantic source remains exact");
    assert_eq!(stable.selection.start_line, row_count - 8);
    assert_eq!(stable.visual_offset, (row_count - 8) as u32);
    let TranscriptCommitState::Stable(anchor) = &runtime.transcript_commit_state else {
        panic!("complete oversized source installs a stable anchor");
    };
    assert_eq!(anchor.total_visual_rows, row_count as u32);
}

#[test]
fn folded_inexact_growth_advances_only_materialized_viewport_rows() {
    let folded_rows = 4;
    let grown_flow = b"summary\ng00000\ng00001\ng00002\ng00003\ng00004\ng00005\ng00006\ng00007";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(16, 12, 8),
        ..TranscriptRuntime::default()
    };
    runtime.viewport.owned_top_row = 5;
    let source = test_folded_source(grown_flow, runtime.layout.cols(), 1);
    let mut prepared = folded_growth_prepared_for_test(&runtime, &source, folded_rows);
    assert_eq!(prepared.source_visual_offset(), 8);
    assert_eq!(prepared.source_total_visual_rows(), 12);

    runtime.transcript_commit_state = TranscriptCommitState::Recovering(TranscriptRecoveryReceipt {
        accepted_visual_offset: 0,
        accepted_history_visual_offset: 0,
        attempt_visual_offset: 8,
        attempt_total_visual_rows: 12,
        materialized_visual_offset: 0,
        materialized_visual_rows: 4,
        materialized_flow_len: None,
        remaining_resize_reflow_rows: 0,
        remaining_semantic_rows: 8,
        remaining_semantic_progress_rows: 8,
        remaining_unplanned_scroll_rows: 0,
        attempt_cols: 16,
        attempt_resize_history_row_delta: None,
        attempt_resize_history_committed: true,
        projection_rebase_pending: false,
        tracks_semantic_progress: true,
        flow: grown_flow.to_vec(),
        flow_owned: true,
        presentation_resume_bytes: Vec::new(),
        presentation_pending_wrap: false,
        presentation_valid: false,
        cursor_row: 8,
        cursor_col: 1,
        document_append_committed: false,
        measured_history_origin: None,
        row_provenance: Vec::new(),
        normal_buffer_recovery_pending: false,
    });
    runtime.committed_frame_layout =
        CommittedLayoutSnapshot::from_paint_plan(test_paint_plan(&runtime, prepared.selection));

    let first_facts = runtime.plan_transcript_scroll(&prepared);
    assert!(first_facts.recovery_progress_compatible);
    assert!(first_facts.recovery_tracks_semantic_progress);
    assert_eq!(first_facts.semantic_rows, 8);
    assert_eq!(first_facts.planned_rows, 4);
    let first_scroll_plan = frame_scroll_plan::merge(
        runtime.layout.rows(),
        runtime.viewport.owned_top_row,
        4,
        u32::from(first_facts.planned_rows),
    );
    assert_eq!(first_scroll_plan.accepted_inline_rows(8), 4);
    let mut first_plan = test_paint_plan(&runtime, prepared.selection);
    let mut first = resolve_and_seal_transcript_transition_for_test(
        &mut runtime,
        &source,
        &mut prepared,
        CommittedLayoutSnapshot::from_paint_plan(first_plan),
        &mut first_plan,
        first_scroll_plan,
    )
    .expect("first inexact folded projection resolves");
    assert_eq!(
        (
            first.materialized.visual_offset,
            first.history_visual_offset,
            first.scroll_plan.terminal_scroll_rows,
            first.scroll_plan.requested_inline_advance_rows,
            first.semantic_rows,
            first.semantic_progress_rows,
        ),
        (4, 4, 8, 4, 8, 8)
    );
    assert_eq!(first.materialized.visual_rows, 4);
    assert_eq!(first.materialized.flow_len, None);
    let first_cursor = (first.cursor_row, first.cursor_col);
    runtime.ack_preserved_row_release_assume_valid(first_scroll_plan, 8);
    runtime.consume_transcript_transition(
        &mut first,
        FrameCommitResult {
            bytes_written: 1,
            changed_cells: 1,
            full_repaint: true,
            terminal_scroll_rows_committed: 8,
            scroll_commit_receipt: None,
            scroll_attribution: FrameScrollAttribution::default(),
            document_append_committed: false,
            committed_cursor_row: first_cursor.0,
            committed_cursor_col: first_cursor.1,
            committed_cursor_visible: true,
            shadow_state: crate::terminal_diff::ShadowCommitState::Committed,
            next_invalidation: FrameInvalidationSet::empty(),
        },
    );
    assert_eq!(runtime.transcript_commit_diagnostic().remaining_inline_rows, 4);

    let retry_source = test_folded_source(grown_flow, runtime.layout.cols(), 1);
    let mut retry_prepared = folded_growth_prepared_for_test(&runtime, &retry_source, folded_rows);
    let retry_facts = runtime.plan_transcript_scroll(&retry_prepared);
    assert_eq!(retry_facts.semantic_rows, 4);
    assert_eq!(retry_facts.planned_rows, 4);
    let retry = commit_prepared_accepting_for_test(
        &mut runtime,
        &retry_source,
        &mut retry_prepared,
        4,
        crate::terminal_diff::ShadowCommitState::Committed,
    )
    .expect("second inexact folded projection commits");
    assert_eq!(retry.materialized.visual_offset, 8);
    assert_eq!(
        runtime.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Stable
    );
    let stable = runtime
        .stable_transcript_projection_for_flow(grown_flow)
        .expect("inexact recovery converges after both viewport projections");
    assert_eq!(stable.visual_offset, 8);
}

#[test]
fn measured_history_origin_matrix_restores_hard_soft_wide_and_folded_sources() {
    struct Case {
        source_cols: u16,
        target_cols: u16,
        positive_delta: i32,
        flow: &'static [u8],
        folded: bool,
    }

    let cases = [
            Case {
                source_cols: 24,
                target_cols: 12,
                positive_delta: 2,
                flow: b"hard 00\nhard 01\nhard 02\nhard 03\nhard 04\nhard 05\nhard 06\nhard 07\nhard 08\nhard 09\nhard 10\nhard 11\n",
                folded: false,
            },
            Case {
                source_cols: 20,
                target_cols: 8,
                positive_delta: 3,
                flow: b"soft-wrap-alpha-000\nsoft-wrap-beta-001\nsoft-wrap-gamma-002\nsoft-wrap-delta-003\nsoft-wrap-epsilon-004\nsoft-wrap-zeta-005\nsoft-wrap-eta-006\nsoft-wrap-theta-007\nsoft-wrap-iota-008\nsoft-wrap-kappa-009\n",
                folded: false,
            },
            Case {
                source_cols: 16,
                target_cols: 8,
                positive_delta: 2,
                flow: "wide 界界 00\nwide 界界 01\nwide 界界 02\nwide 界界 03\nwide 界界 04\nwide 界界 05\nwide 界界 06\nwide 界界 07\nwide 界界 08\nwide 界界 09\nwide 界界 10\nwide 界界 11\n".as_bytes(),
                folded: false,
            },
            Case {
                source_cols: 24,
                target_cols: 12,
                positive_delta: 2,
                flow: b"head abcdefghij\nsummary\ntail 00 abcdefghij\ntail 01 abcdefghij\ntail 02 abcdefghij\ntail 03 abcdefghij\ntail 04 abcdefghij\ntail 05 abcdefghij\n",
                folded: true,
            },
            Case {
                source_cols: 30,
                target_cols: 10,
                positive_delta: 3,
                flow: b"head abcdefghij\nsummary\ntail 00 abcdefghij\ntail 01 abcdefghij\ntail 02 abcdefghij\ntail 03 abcdefghij\ntail 04 abcdefghij\ntail 05 abcdefghij\n",
                folded: true,
            },
        ];

    for case in cases {
        let mut runtime = TranscriptRuntime {
            layout: transcript_test_layout(case.source_cols, 12, 8),
            transcript_depth: if case.folded {
                TranscriptDepth::Full
            } else {
                TranscriptDepth::Inline
            },
            ..TranscriptRuntime::default()
        };
        if case.folded {
            runtime
                .store
                .command
                .folded_command_blocks
                .push(command_output_runtime::FoldedCommandBlock {
                    summary_transcript_index: 2,
                    lines: vec![
                        command_output_runtime::CommandOutputLine {
                            text: b"folded output alpha".to_vec(),
                            ..Default::default()
                        },
                        command_output_runtime::CommandOutputLine {
                            text: b"folded output beta".to_vec(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                });
        }

        let source = if case.folded {
            test_folded_source(case.flow, case.source_cols, 2)
        } else {
            test_source(case.flow, case.source_cols)
        };
        let prepared = prepare_test_source_for_current_area(&runtime, &source);
        let source_origin = prepared.source_visual_offset();
        install_stable_anchor_for_test(
            &mut runtime,
            case.flow,
            prepared.selection,
            source_origin,
            prepared.cursor.row,
            prepared.cursor.col,
            700,
        );

        runtime.layout = transcript_test_layout(case.target_cols, 8, 4);
        runtime.resize_history_row_delta = Some(case.positive_delta);
        let target_source = if case.folded {
            test_folded_source(case.flow, case.target_cols, 2)
        } else {
            test_source(case.flow, case.target_cols)
        };
        let mut target = runtime.prepare_transcript_surface_paint_from_source_for_frame(
            &target_source,
            FrameRect {
                top: runtime.viewport.owned_top_row,
                bottom: runtime.layout.content_bottom(),
            },
            true,
        );
        let origin = target
            .measured_history_origin
            .expect("positive measured resize retains the source origin");
        assert_eq!(origin.source_cols, case.source_cols);
        assert_eq!(origin.source_visual_offset, source_origin);
        commit_prepared_for_test(&mut runtime, &target_source, &mut target).expect("target projection commits");

        runtime.layout = transcript_test_layout(case.source_cols, 12, 8);
        runtime.resize_history_row_delta = Some(0);
        let restored_source = if case.folded {
            test_folded_source(case.flow, case.source_cols, 2)
        } else {
            test_source(case.flow, case.source_cols)
        };
        let mut restored = runtime.prepare_transcript_surface_paint_from_source_for_frame(
            &restored_source,
            FrameRect {
                top: runtime.viewport.owned_top_row,
                bottom: runtime.layout.content_bottom(),
            },
            true,
        );
        assert_eq!(restored.source_visual_offset(), source_origin);
        assert!(restored.measured_history_origin_consumed);
        commit_prepared_for_test(&mut runtime, &restored_source, &mut restored).expect("restored projection commits");
        let TranscriptCommitState::Stable(stable) = &runtime.transcript_commit_state else {
            panic!("restoration must settle");
        };
        assert_eq!(stable.visual_offset, source_origin);
        assert!(stable.measured_history_origin.is_none());
    }
}

#[test]
fn narrow_to_wide_origin_rebase_survives_repeated_partial_commits_then_appends() {
    let flow = b"abcdefghijklmnopqrstuvwxyz0123456789\none\ntwo\nthree\nfour\nfive\n";
    let grown_flow = b"abcdefghijklmnopqrstuvwxyz0123456789\none\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(5, 8, 4),
        ..TranscriptRuntime::default()
    };
    let stable_source = test_source(flow, runtime.layout.cols());
    let stable = prepare_test_source_for_current_area(&runtime, &stable_source);
    let narrow_offset = stable.source_visual_offset();
    assert!(narrow_offset > 0);
    install_stable_anchor_for_test(
        &mut runtime,
        flow,
        stable.selection,
        narrow_offset,
        stable.cursor.row,
        stable.cursor.col,
        420,
    );

    runtime.layout = transcript_test_layout(20, 8, 4);
    let wide_source = test_source(flow, runtime.layout.cols());
    let mut first = prepare_test_source_for_current_area(&runtime, &wide_source);
    let wide_offset = first.source_visual_offset();
    assert!(wide_offset < narrow_offset);

    let first_facts = runtime.plan_transcript_scroll(&first);
    assert!(first_facts.recovery_rebase);
    assert_eq!(
        (
            first_facts.resize_reflow_rows,
            first_facts.semantic_rows,
            first_facts.planned_rows,
        ),
        (0, 0, 0)
    );
    let first_transition = commit_prepared_accepting_for_test(
        &mut runtime,
        &wide_source,
        &mut first,
        0,
        crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
    )
    .expect("first partial rebase");
    assert!(first_transition.recovery_rebase);
    assert!(first_transition.document_append.is_empty());
    let first_recovery = runtime.transcript_commit_diagnostic();
    assert_eq!(first_recovery.state, TranscriptCommitDiagnosticState::Recovering);
    assert_eq!(first_recovery.visual_offset, wide_offset);
    assert_eq!(first_recovery.remaining_inline_rows, 0);
    assert!(runtime.stable_transcript_projection_for_flow(flow).is_none());

    let repeated_source = test_source(flow, runtime.layout.cols());
    let mut repeated = prepare_test_source_for_current_area(&runtime, &repeated_source);
    let repeated_facts = runtime.plan_transcript_scroll(&repeated);
    assert!(repeated_facts.recovery_rebase);
    assert_eq!((repeated_facts.semantic_rows, repeated_facts.planned_rows), (0, 0));
    let repeated_transition = commit_prepared_accepting_for_test(
        &mut runtime,
        &repeated_source,
        &mut repeated,
        0,
        crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
    )
    .expect("repeated partial rebase");
    assert!(repeated_transition.document_append.is_empty());
    assert_eq!(runtime.transcript_commit_diagnostic().visual_offset, wide_offset);

    let complete_source = test_source(flow, runtime.layout.cols());
    let mut complete = prepare_test_source_for_current_area(&runtime, &complete_source);
    assert!(runtime.plan_transcript_scroll(&complete).recovery_rebase);
    let complete_transition = commit_prepared_accepting_for_test(
        &mut runtime,
        &complete_source,
        &mut complete,
        0,
        crate::terminal_diff::ShadowCommitState::Committed,
    )
    .expect("complete projection rebase");
    assert!(complete_transition.document_append.is_empty());
    assert_eq!(
        runtime.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Stable
    );
    let stable_projection = runtime
        .stable_transcript_projection_for_flow(flow)
        .expect("wide projection stabilizes");
    assert_eq!(stable_projection.visual_offset, wide_offset);

    let append_source = test_source(grown_flow, runtime.layout.cols());
    let mut append = prepare_test_source_for_current_area(&runtime, &append_source);
    let append_facts = runtime.plan_transcript_scroll(&append);
    assert!(!append_facts.recovery_rebase);
    assert!(append_facts.semantic_rows > 0);
    let scroll_plan = frame_scroll_plan::merge(
        runtime.layout.rows(),
        runtime.viewport.owned_top_row,
        0,
        u32::from(append_facts.planned_rows),
    );
    let mut plan = test_paint_plan(&runtime, append.selection);
    let append_transition = resolve_and_seal_transcript_transition_for_test(
        &mut runtime,
        &append_source,
        &mut append,
        CommittedLayoutSnapshot::from_paint_plan(plan),
        &mut plan,
        scroll_plan,
    )
    .expect("append after completed rebase");
    assert_eq!(append_transition.document_append.bytes, b"six\r\nseven\r\neight\r\n");
}

#[test]
fn wide_to_narrow_origin_rebase_retains_resize_debt_until_exhausted() {
    let flow = b"stable\nbase\n";
    let grown_flow = b"stable\nbase\nnext\n";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };
    enter_resize_reflow_recovery_for_test(
        &mut runtime,
        1,
        crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
    )
    .expect("enter resize-reflow recovery");

    let repeated_source = test_source(flow, runtime.layout.cols());
    let mut repeated = prepare_test_source_for_current_area(&runtime, &repeated_source);
    let repeated_facts = runtime.plan_transcript_scroll(&repeated);
    assert!(repeated_facts.recovery_rebase);
    assert_eq!(
        (
            repeated_facts.resize_reflow_rows,
            repeated_facts.semantic_rows,
            repeated_facts.planned_rows,
        ),
        (1, 0, 1)
    );
    let repeated_transition = commit_prepared_accepting_for_test(
        &mut runtime,
        &repeated_source,
        &mut repeated,
        0,
        crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
    )
    .expect("repeat partial resize rebase");
    assert!(repeated_transition.document_append.is_empty());
    let recovery = runtime.transcript_commit_diagnostic();
    assert_eq!(recovery.state, TranscriptCommitDiagnosticState::Recovering);
    assert_eq!(recovery.remaining_inline_rows, 1);
    assert!(runtime.stable_transcript_projection_for_flow(flow).is_none());

    let complete_source = test_source(flow, runtime.layout.cols());
    let mut complete = prepare_test_source_for_current_area(&runtime, &complete_source);
    let complete_facts = runtime.plan_transcript_scroll(&complete);
    assert!(complete_facts.recovery_rebase);
    assert_eq!(
        (complete_facts.resize_reflow_rows, complete_facts.planned_rows,),
        (1, 1)
    );
    let complete_transition = commit_prepared_accepting_for_test(
        &mut runtime,
        &complete_source,
        &mut complete,
        1,
        crate::terminal_diff::ShadowCommitState::Committed,
    )
    .expect("exhaust resize-reflow debt");
    assert!(complete_transition.document_append.is_empty());
    assert_eq!(
        runtime.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Stable
    );
    assert_eq!(runtime.transcript_commit_diagnostic().remaining_inline_rows, 0);

    let append_source = test_source(grown_flow, runtime.layout.cols());
    let mut append = prepare_test_source_for_current_area(&runtime, &append_source);
    let append_facts = runtime.plan_transcript_scroll(&append);
    assert!(!append_facts.recovery_rebase);
    assert!(append_facts.semantic_rows > 0);
    let scroll_plan = frame_scroll_plan::merge(
        runtime.layout.rows(),
        runtime.viewport.owned_top_row,
        0,
        u32::from(append_facts.planned_rows),
    );
    let mut plan = test_paint_plan(&runtime, append.selection);
    let append_transition = resolve_and_seal_transcript_transition_for_test(
        &mut runtime,
        &append_source,
        &mut append,
        CommittedLayoutSnapshot::from_paint_plan(plan),
        &mut plan,
        scroll_plan,
    )
    .expect("append after resize rebase");
    assert_eq!(append_transition.document_append.bytes, b"next\r\n");
}

#[test]
fn measured_history_rebase_does_not_create_semantic_debt() {
    let flow = b"0\n1\n2\n3\n4\n5\n6\n7";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 10, 6),
        ..TranscriptRuntime::default()
    };
    let stable_source = test_source(flow, runtime.layout.cols());
    let stable = prepare_test_source_for_current_area(&runtime, &stable_source);
    let stable_offset = stable.source_visual_offset();
    install_stable_anchor_for_test(
        &mut runtime,
        flow,
        stable.selection,
        stable_offset,
        stable.cursor.row,
        stable.cursor.col,
        421,
    );

    runtime.layout = transcript_test_layout(20, 8, 4);
    runtime.resize_history_row_delta = Some(2);
    let first_source = test_source(flow, runtime.layout.cols());
    let mut first = prepare_test_source_for_current_area(&runtime, &first_source);
    let measured_offset = first.source_visual_offset();
    assert!(measured_offset > stable_offset);
    let first_facts = runtime.plan_transcript_scroll(&first);
    assert!(first_facts.recovery_rebase);
    assert_eq!(
        (
            first_facts.resize_reflow_rows,
            first_facts.semantic_rows,
            first_facts.planned_rows,
        ),
        (0, 0, 0)
    );
    commit_prepared_accepting_for_test(
        &mut runtime,
        &first_source,
        &mut first,
        0,
        crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
    )
    .expect("partial measured-history rebase");
    assert_eq!(
        runtime.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Recovering
    );

    let repeated_source = test_source(flow, runtime.layout.cols());
    let mut repeated = prepare_test_source_for_current_area(&runtime, &repeated_source);
    let repeated_facts = runtime.plan_transcript_scroll(&repeated);
    assert!(repeated_facts.recovery_rebase);
    assert_eq!((repeated_facts.semantic_rows, repeated_facts.planned_rows), (0, 0));
    commit_prepared_accepting_for_test(
        &mut runtime,
        &repeated_source,
        &mut repeated,
        0,
        crate::terminal_diff::ShadowCommitState::Committed,
    )
    .expect("complete measured-history rebase");
    runtime.resize_history_row_delta = None;

    let stable = runtime
        .stable_transcript_projection_for_flow(flow)
        .expect("measured projection stabilizes");
    assert_eq!(stable.visual_offset, measured_offset);
}

#[test]
fn overlay_frame_retains_an_exact_end_measured_history_floor() {
    let flow = b"0\n1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(48, 40, 36),
        ..TranscriptRuntime::default()
    };
    let source = test_source(flow, runtime.layout.cols());
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    let history_offset = total_visual_rows_for_test(&prepared.line_visual_rows);
    let mut history_selection = prepared.selection;
    history_selection.start_line = prepared.line_visual_rows.len();
    history_selection.partial_skip_rows = 0;
    history_selection.last_visible_row = 1;

    let mut plan = test_paint_plan(&runtime, prepared.selection);
    plan.activity = ActivityPlacement::OverlayEntry(1);
    let committed_layout = CommittedLayoutSnapshot::from_paint_plan(plan);
    runtime.committed_frame_layout = committed_layout;
    install_stable_anchor_for_test(
        &mut runtime,
        flow,
        history_selection,
        history_offset,
        1,
        1,
        committed_layout.layout_id,
    );

    let facts = runtime.plan_transcript_scroll(&prepared);
    let scroll_plan = frame_scroll_plan::merge(
        runtime.layout.rows(),
        runtime.viewport.owned_top_row,
        0,
        u32::from(facts.planned_rows),
    );
    let transition = resolve_and_seal_transcript_transition_for_test(
        &mut runtime,
        &source,
        &mut prepared,
        committed_layout,
        &mut plan,
        scroll_plan,
    )
    .expect("overlay transition resolves");

    assert_eq!(transition.visual_offset, history_offset);
    assert_eq!(transition.selection.start_line, prepared.line_visual_rows.len());
}

#[test]
fn positive_measured_shrink_retains_a_split_origin_without_an_endpoint() {
    let flow = b"line 00 abcdefghij\nline 01 abcdefghij\nline 02 abcdefghij\nline 03 abcdefghij\nline 04 abcdefghij\nline 05 abcdefghij\nline 06 abcdefghij\nline 07 abcdefghij\nline 08 abcdefghij\nline 09 abcdefghij\n";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(24, 12, 8),
        ..TranscriptRuntime::default()
    };
    let wide_source = test_source(flow, runtime.layout.cols());
    let wide = prepare_test_source_for_current_area(&runtime, &wide_source);
    let mut split_selection = wide.selection;
    split_selection.split_active = true;
    split_selection.split_prefix_lines = 1;
    split_selection.split_suffix_start_line = split_selection.start_line;
    let source_origin = wide.source_visual_offset();
    install_stable_anchor_for_test(
        &mut runtime,
        flow,
        split_selection,
        source_origin,
        wide.cursor.row,
        wide.cursor.col,
        705,
    );

    runtime.layout = transcript_test_layout(12, 8, 4);
    runtime.resize_history_row_delta = Some(2);
    let narrow_source = test_source(flow, runtime.layout.cols());
    let narrow = runtime.prepare_transcript_surface_paint_from_source_for_frame(
        &narrow_source,
        FrameRect {
            top: runtime.viewport.owned_top_row,
            bottom: runtime.layout.content_bottom(),
        },
        true,
    );
    let origin = narrow
        .measured_history_origin
        .expect("positive shrink retains measured origin");
    assert_eq!(origin.source_cols, 24);
    assert_eq!(origin.source_visual_offset, source_origin);
    assert!(origin.endpoint.is_none());
}

#[test]
fn negative_measured_rewind_consumes_the_retained_exact_origin() {
    let flow = b"abcdefghijklmnopqrst\nabcdefghijklmnopqrst\nabcdefghijklmnopqrst\nabcdefghijklmnopqrst\nabcdefghijklmnopqrst\nabcdefghijklmnopqrst\nabcdefghijklmnopqrst\nabcdefghijklmnopqrst\nabcdefghijklmnopqrst\nabcdefghijklmnopqrst\nabcdefghijklmnopqrst\nabcdefghijklmnopqrst\n";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(24, 12, 8),
        ..TranscriptRuntime::default()
    };
    let wide_source = test_source(flow, runtime.layout.cols());
    let mut wide = prepare_test_source_for_current_area(&runtime, &wide_source);
    set_prepared_visual_offset_for_test(&mut wide, 10);
    install_stable_anchor_for_test(
        &mut runtime,
        flow,
        wide.selection,
        10,
        wide.cursor.row,
        wide.cursor.col,
        708,
    );

    runtime.layout = transcript_test_layout(12, 8, 4);
    runtime.resize_history_row_delta = Some(2);
    let narrow_source = test_source(flow, runtime.layout.cols());
    let mut narrow = runtime.prepare_transcript_surface_paint_from_source_for_frame(
        &narrow_source,
        FrameRect {
            top: runtime.viewport.owned_top_row,
            bottom: runtime.layout.content_bottom(),
        },
        true,
    );
    let origin = narrow
        .measured_history_origin
        .expect("positive resize keeps exact origin");
    narrow.measured_history_origin = Some(MeasuredHistoryOrigin {
        source_cols: origin.source_cols,
        source_visual_offset: origin.source_visual_offset,
        endpoint: Some(MeasuredHistoryEndpoint {
            span_start_flow_offset: 210,
            flow_offset: 231,
            hard_row_cols: 24,
        }),
    });
    assert_eq!(narrow.source_visual_offset(), 22);
    commit_prepared_for_test(&mut runtime, &narrow_source, &mut narrow).expect("narrow projection commits");

    runtime.layout = transcript_test_layout(18, 10, 6);
    runtime.resize_history_row_delta = Some(-1);
    let rewind_source = test_source(flow, runtime.layout.cols());
    let mut rewound = runtime.prepare_transcript_surface_paint_from_source_for_frame(
        &rewind_source,
        FrameRect {
            top: runtime.viewport.owned_top_row,
            bottom: runtime.layout.content_bottom(),
        },
        true,
    );
    assert_eq!(rewound.source_visual_offset(), 21);
    assert!(rewound.measured_history_origin_consumed);
    commit_prepared_for_test(&mut runtime, &rewind_source, &mut rewound).expect("rewound projection commits");
    let stable = runtime
        .stable_transcript_projection_for_flow(flow)
        .expect("rewound projection stabilizes");
    assert!(stable.measured_history_origin.is_none());
}

#[test]
fn committed_resize_deferral_installs_target_layout_before_recovery() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };

    let target_layout =
        enter_resize_reflow_recovery_for_test(&mut runtime, 0, crate::terminal_diff::ShadowCommitState::Committed)
            .expect("commit target layout while retaining resize debt");

    assert_eq!(runtime.committed_frame_layout, target_layout);
    assert_eq!(
        runtime.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Recovering
    );
    assert_eq!(runtime.transcript_commit_diagnostic().remaining_inline_rows, 2);
}

#[test]
fn zero_measured_history_only_consumes_an_origin_at_its_source_width() {
    let flow = b"line 00 abcdefghij\nline 01 abcdefghij\nline 02 abcdefghij\nline 03 abcdefghij\nline 04 abcdefghij\nline 05 abcdefghij\n";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(12, 8, 4),
        ..TranscriptRuntime::default()
    };
    let source = test_source(flow, 12);
    let prepared = prepare_test_source_for_current_area(&runtime, &source);
    let offset = prepared.source_visual_offset();
    install_stable_anchor_with_origin_for_test(
        &mut runtime,
        flow,
        prepared.selection,
        offset,
        prepared.cursor.row,
        prepared.cursor.col,
        706,
        Some(MeasuredHistoryOrigin {
            source_cols: 24,
            source_visual_offset: 1,
            endpoint: None,
        }),
    );

    runtime.resize_history_row_delta = Some(0);
    let same_width = runtime.prepare_transcript_surface_paint_from_source_for_frame(
        &source,
        FrameRect {
            top: runtime.viewport.owned_top_row,
            bottom: runtime.layout.content_bottom(),
        },
        true,
    );
    assert_eq!(same_width.source_visual_offset(), offset);
    assert!(!same_width.measured_history_origin_consumed);

    runtime.layout = transcript_test_layout(18, 10, 6);
    let middle_source = test_source(flow, 18);
    let middle = runtime.prepare_transcript_surface_paint_from_source_for_frame(
        &middle_source,
        FrameRect {
            top: runtime.viewport.owned_top_row,
            bottom: runtime.layout.content_bottom(),
        },
        true,
    );
    assert!(!middle.measured_history_origin_consumed);

    runtime.layout = transcript_test_layout(24, 12, 8);
    let source_width = test_source(flow, 24);
    let restored = runtime.prepare_transcript_surface_paint_from_source_for_frame(
        &source_width,
        FrameRect {
            top: runtime.viewport.owned_top_row,
            bottom: runtime.layout.content_bottom(),
        },
        true,
    );
    assert!(restored.measured_history_origin_consumed);
    assert_eq!(restored.source_visual_offset(), 1);
}

#[test]
fn incompatible_replacement_clears_the_measured_history_origin() {
    let flow = b"stable 0\nstable 1\nstable 2\nstable 3\nstable 4\nstable 5\n";
    let replacement = b"replacement 0\nreplacement 1\nreplacement 2\nreplacement 3\n";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(12, 8, 4),
        ..TranscriptRuntime::default()
    };
    let source = test_source(flow, 12);
    let prepared = prepare_test_source_for_current_area(&runtime, &source);
    install_stable_anchor_with_origin_for_test(
        &mut runtime,
        flow,
        prepared.selection,
        prepared.source_visual_offset(),
        prepared.cursor.row,
        prepared.cursor.col,
        709,
        Some(MeasuredHistoryOrigin {
            source_cols: 24,
            source_visual_offset: 2,
            endpoint: None,
        }),
    );

    let replacement_source = test_source(replacement, 12);
    let mut replacement_prepared = prepare_test_source_for_current_area(&runtime, &replacement_source);
    commit_prepared_for_test(&mut runtime, &replacement_source, &mut replacement_prepared)
        .expect("replacement commits");

    let TranscriptCommitState::Stable(stable) = &runtime.transcript_commit_state else {
        panic!("replacement must settle");
    };
    assert!(stable.measured_history_origin.is_none());
}

#[test]
fn zero_measured_reverse_restores_origin_after_recovery_or_compatible_growth() {
    #[derive(Clone, Copy)]
    enum Intermediate {
        RecoveryReceipt,
        CompatibleGrowth,
    }

    let flow = b"line 00 abcdefghij\nline 01 abcdefghij\nline 02 abcdefghij\nline 03 abcdefghij\nline 04 abcdefghij\nline 05 abcdefghij\nline 06 abcdefghij\nline 07 abcdefghij\nline 08 abcdefghij\nline 09 abcdefghij\nline 10 abcdefghij\nline 11 abcdefghij\n";
    let grown_flow = [flow.as_slice(), b"compatible append\n"].concat();

    for intermediate in [Intermediate::RecoveryReceipt, Intermediate::CompatibleGrowth] {
        let mut runtime = TranscriptRuntime {
            layout: transcript_test_layout(24, 12, 8),
            ..TranscriptRuntime::default()
        };
        let wide_source = test_source(flow, runtime.layout.cols());
        let mut wide = prepare_test_source_for_current_area(&runtime, &wide_source);
        let source_origin = wide.source_visual_offset() + 2;
        set_prepared_visual_offset_for_test(&mut wide, source_origin);
        install_stable_anchor_for_test(
            &mut runtime,
            flow,
            wide.selection,
            source_origin,
            wide.cursor.row,
            wide.cursor.col,
            710,
        );

        runtime.layout = transcript_test_layout(12, 8, 4);
        runtime.resize_history_row_delta = Some(2);
        let narrow_source = test_source(flow, runtime.layout.cols());
        let mut narrow = runtime.prepare_transcript_surface_paint_from_source_for_frame(
            &narrow_source,
            FrameRect {
                top: runtime.viewport.owned_top_row,
                bottom: runtime.layout.content_bottom(),
            },
            true,
        );
        match intermediate {
            Intermediate::RecoveryReceipt => {
                commit_prepared_partially_for_test(&mut runtime, &narrow_source, &mut narrow)
                    .expect("partial narrow projection enters recovery");
                assert_eq!(
                    runtime.transcript_commit_diagnostic().state,
                    TranscriptCommitDiagnosticState::Recovering
                );
                let TranscriptCommitState::Recovering(receipt) = &runtime.transcript_commit_state else {
                    panic!("partial projection must retain a recovery receipt");
                };
                assert_eq!(
                    receipt
                        .measured_history_origin
                        .expect("recovery retains measured origin")
                        .source_visual_offset,
                    source_origin
                );
            }
            Intermediate::CompatibleGrowth => {
                commit_prepared_for_test(&mut runtime, &narrow_source, &mut narrow).expect("narrow projection commits");
                runtime.resize_history_row_delta = None;
                let grown_narrow_source = test_source(&grown_flow, runtime.layout.cols());
                let mut grown_narrow = runtime.prepare_transcript_surface_paint_from_source_for_frame(
                    &grown_narrow_source,
                    FrameRect {
                        top: runtime.viewport.owned_top_row,
                        bottom: runtime.layout.content_bottom(),
                    },
                    true,
                );
                commit_prepared_for_test(&mut runtime, &grown_narrow_source, &mut grown_narrow)
                    .expect("compatible growth commits");
                let TranscriptCommitState::Stable(stable) = &runtime.transcript_commit_state else {
                    panic!("compatible growth must stabilize");
                };
                assert_eq!(
                    stable
                        .measured_history_origin
                        .expect("compatible growth retains measured origin")
                        .source_visual_offset,
                    source_origin
                );
            }
        }

        let restore_flow = match intermediate {
            Intermediate::RecoveryReceipt => flow.as_slice(),
            Intermediate::CompatibleGrowth => grown_flow.as_slice(),
        };
        runtime.layout = transcript_test_layout(24, 12, 8);
        runtime.resize_history_row_delta = Some(0);
        let restored_source = test_source(restore_flow, runtime.layout.cols());
        let mut restored = runtime.prepare_transcript_surface_paint_from_source_for_frame(
            &restored_source,
            FrameRect {
                top: runtime.viewport.owned_top_row,
                bottom: runtime.layout.content_bottom(),
            },
            true,
        );
        assert_eq!(restored.source_visual_offset(), source_origin);
        assert!(restored.measured_history_origin_consumed);
        commit_prepared_for_test(&mut runtime, &restored_source, &mut restored)
            .expect("zero reverse restores source projection");

        let TranscriptCommitState::Stable(stable) = &runtime.transcript_commit_state else {
            panic!("restored projection must stabilize");
        };
        assert_eq!(stable.visual_offset, source_origin);
        assert!(stable.measured_history_origin.is_none());

        runtime.resize_history_row_delta = None;
        let append = b"post-restore append 0\npost-restore append 1\npost-restore append 2\npost-restore append 3\npost-restore append 4\npost-restore append 5\n";
        let appended = [restore_flow, append.as_slice()].concat();
        let appended_source = test_source(&appended, runtime.layout.cols());
        let mut appended_prepared = prepare_test_source_for_current_area(&runtime, &appended_source);
        let facts = runtime.plan_transcript_scroll(&appended_prepared);
        assert!(!facts.recovery_rebase);
        let scroll_plan = frame_scroll_plan::merge(
            runtime.layout.rows(),
            runtime.viewport.owned_top_row,
            0,
            u32::from(facts.planned_rows),
        );
        let mut plan = test_paint_plan(&runtime, appended_prepared.selection);
        let transition = resolve_and_seal_transcript_transition_for_test(
            &mut runtime,
            &appended_source,
            &mut appended_prepared,
            CommittedLayoutSnapshot::from_paint_plan(plan),
            &mut plan,
            scroll_plan,
        )
        .expect("append resumes after restored origin");
        assert_eq!(
                transition.document_append.bytes,
                b"post-restore append 0\r\npost-restore append 1\r\npost-restore append 2\r\npost-restore append 3\r\npost-restore append 4\r\npost-restore append 5\r\n"
            );
    }
}

#[test]
fn unrepresentable_zero_reverse_uses_the_natural_projection() {
    let flow = b"line 00\nline 01\nline 02\nline 03\nline 04\nline 05\n";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(12, 8, 4),
        ..TranscriptRuntime::default()
    };
    let narrow_source = test_source(flow, runtime.layout.cols());
    let narrow = prepare_test_source_for_current_area(&runtime, &narrow_source);
    install_stable_anchor_with_origin_for_test(
        &mut runtime,
        flow,
        narrow.selection,
        narrow.source_visual_offset(),
        narrow.cursor.row,
        narrow.cursor.col,
        730,
        Some(MeasuredHistoryOrigin {
            source_cols: 24,
            source_visual_offset: 99,
            endpoint: None,
        }),
    );

    runtime.layout = transcript_test_layout(24, 12, 8);
    runtime.resize_history_row_delta = None;
    let wide_source = test_source(flow, runtime.layout.cols());
    let natural = prepare_test_source_for_current_area(&runtime, &wide_source);
    runtime.resize_history_row_delta = Some(0);
    let rebased = runtime.prepare_transcript_surface_paint_from_source_for_frame(
        &wide_source,
        FrameRect {
            top: runtime.viewport.owned_top_row,
            bottom: runtime.layout.content_bottom(),
        },
        true,
    );

    assert_eq!(rebased.source_visual_offset(), natural.source_visual_offset());
    assert!(rebased.measured_history_origin_consumed);
}

#[test]
fn measured_resize_excludes_synthetic_fallback_but_unmeasured_recovery_keeps_it() {
    let flow = b"stable 00\nstable 01\nstable 02\nstable 03\nstable 04\nstable 05\nstable 06\nstable 07\nstable 08\nstable 09\nstable 10\nstable 11\nstable 12\nstable 13\nstable 14\nstable 15\nstable 16\nstable 17\nstable 18\nstable 19\n";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };
    install_stable_anchor_for_test(
        &mut runtime,
        flow,
        ViewportSelection {
            top_row: 1,
            bottom_row: 4,
            last_visible_row: 4,
            ..test_selection(0)
        },
        0,
        4,
        1,
        46,
    );
    let mut shadow = Grid::new(20, 8).expect("valid measured resize grid");
    shadow
        .feed(b"\x1b[1;20Hx\x1b[8;1H")
        .expect("seed synthetic resize fallback");
    runtime.viewport.viewport_clear_pending = true;
    runtime.layout = transcript_test_layout(10, 8, 2);

    runtime.resize_history_row_delta = Some(2);
    let measured_source = test_source(flow, runtime.layout.cols());
    let mut measured = runtime.prepare_transcript_surface_paint_from_source_for_frame(
        &measured_source,
        FrameRect {
            top: runtime.viewport.owned_top_row,
            bottom: runtime.layout.content_bottom(),
        },
        true,
    );
    let measured_facts = runtime.plan_transcript_scroll_for_frame_with_shadow_grid(&measured, false, false, &shadow);
    assert!(measured_facts.recovery_rebase);
    assert_eq!(
        (
            measured_facts.resize_reflow_rows,
            measured_facts.semantic_rows,
            measured_facts.planned_rows,
        ),
        (0, 0, 0)
    );
    let measured_endpoint = measured
        .measured_history_origin
        .expect("measured resize retains an origin")
        .endpoint;

    runtime.resize_history_row_delta = Some(0);
    let zero_source = test_source(flow, runtime.layout.cols());
    let zero = runtime.prepare_transcript_surface_paint_from_source_for_frame(
        &zero_source,
        FrameRect {
            top: runtime.viewport.owned_top_row,
            bottom: runtime.layout.content_bottom(),
        },
        true,
    );
    let zero_facts = runtime.plan_transcript_scroll_for_frame_with_shadow_grid(&zero, false, false, &shadow);
    assert_eq!(
        (
            zero_facts.resize_reflow_rows,
            zero_facts.semantic_rows,
            zero_facts.planned_rows,
        ),
        (0, 0, 0)
    );

    runtime.resize_history_row_delta = None;
    let fallback_source = test_source(flow, runtime.layout.cols());
    let fallback = prepare_test_source_for_current_area(&runtime, &fallback_source);
    let fallback_facts = runtime.plan_transcript_scroll_for_frame_with_shadow_grid(&fallback, false, false, &shadow);
    assert_eq!(
        (
            fallback_facts.resize_reflow_rows,
            fallback_facts.semantic_rows,
            fallback_facts.planned_rows,
        ),
        (2, 0, 2)
    );

    runtime.resize_history_row_delta = Some(2);
    commit_prepared_for_test(&mut runtime, &measured_source, &mut measured).expect("measured projection commits");
    let TranscriptCommitState::Stable(stable) = &runtime.transcript_commit_state else {
        panic!("measured projection must stabilize");
    };
    assert_eq!(
        stable
            .measured_history_origin
            .expect("committed projection keeps origin")
            .endpoint,
        measured_endpoint
    );
}

#[test]
fn measured_resize_releases_one_full_transcript_boundary_row() {
    let flow = b"stable 00\nstable 01\nstable 02\nstable 03\nstable 04\nstable 05\nstable 06\nstable 07\nstable 08\nstable 09\nstable 10\nstable 11\nstable 12\nstable 13\nstable 14\nstable 15\nstable 16\nstable 17\nstable 18\nstable 19\n";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        transcript_depth: TranscriptDepth::Full,
        ..TranscriptRuntime::default()
    };
    install_stable_anchor_for_test(
        &mut runtime,
        flow,
        ViewportSelection {
            top_row: 1,
            bottom_row: 4,
            last_visible_row: 4,
            ..test_selection(0)
        },
        0,
        4,
        1,
        46,
    );
    let mut shadow = Grid::new(20, 8).expect("valid measured resize grid");
    shadow
        .feed(b"\x1b[1;20Hx\x1b[8;1H")
        .expect("seed boundary-row geometry");
    runtime.viewport.viewport_clear_pending = true;
    runtime.layout = transcript_test_layout(10, 8, 3);
    runtime.resize_history_row_delta = Some(2);

    let source = test_source(flow, runtime.layout.cols());
    let prepared = prepare_test_source_for_current_area(&runtime, &source);
    let facts = runtime.plan_transcript_scroll_for_frame_with_shadow_grid(&prepared, false, false, &shadow);
    assert!(facts.recovery_rebase);
    assert_eq!(
        (facts.resize_reflow_rows, facts.semantic_rows, facts.planned_rows,),
        (1, 0, 1)
    );
}

#[test]
fn semantic_debt_survives_width_and_measured_history_rebases() {
    let narrow_flow = b"abcdefghijk\none\ntwo\nthree\nfour\nfive\n";
    let narrow_growth = [narrow_flow.as_slice(), b"six\nseven\n"].concat();
    let mut narrow = TranscriptRuntime {
        layout: transcript_test_layout(5, 10, 8),
        ..TranscriptRuntime::default()
    };
    enter_semantic_recovery_for_test(&mut narrow, narrow_flow, 4, 1).expect("enter narrow semantic recovery");
    let retained = narrow.transcript_commit_diagnostic().remaining_inline_rows;
    assert!(retained > 0);
    narrow.layout = transcript_test_layout(20, 10, 4);
    let (first, first_offset) = consume_recovery_attempt_for_test(
        &mut narrow,
        narrow_flow,
        0,
        crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
    )
    .expect("narrow-to-wide rebase");
    assert!(first.recovery_rebase);
    assert_eq!((first.resize_reflow_rows, first.semantic_rows), (0, retained));
    assert_eq!(narrow.transcript_commit_diagnostic().remaining_inline_rows, retained);
    let (growth, growth_offset) = consume_recovery_attempt_for_test(
        &mut narrow,
        &narrow_growth,
        0,
        crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
    )
    .expect("same-source growth during rebase");
    assert!(growth.semantic_rows > retained);
    assert_eq!(growth_offset, first_offset + (growth.semantic_rows - retained));
    let (repeated, repeated_offset) = consume_recovery_attempt_for_test(
        &mut narrow,
        &narrow_growth,
        0,
        crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
    )
    .expect("repeat same-source growth");
    assert_eq!(
        (repeated.semantic_rows, repeated_offset),
        (growth.semantic_rows, growth_offset)
    );
    consume_recovery_attempt_for_test(
        &mut narrow,
        &narrow_growth,
        u16::try_from(repeated.semantic_rows).expect("semantic debt fits"),
        crate::terminal_diff::ShadowCommitState::Committed,
    )
    .expect("settle narrow-to-wide rebase");
    assert_eq!(
        narrow.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Stable
    );

    let wide_growth = b"stable\nbase\ngrowth one\ngrowth two\n";
    let mut wide = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };
    enter_resize_reflow_recovery_for_test(
        &mut wide,
        0,
        crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
    )
    .expect("enter resize recovery");
    let (growth, _) = consume_recovery_attempt_for_test(
        &mut wide,
        wide_growth,
        0,
        crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
    )
    .expect("add semantic debt");
    assert_eq!((growth.resize_reflow_rows, growth.semantic_rows), (2, 2));
    wide.layout = transcript_test_layout(5, 8, 2);
    for (expected_resize, expected_semantic, expected_remaining) in [(2, 2, 3), (1, 2, 2), (0, 2, 1), (0, 1, 0)] {
        let state = if expected_remaining == 0 {
            crate::terminal_diff::ShadowCommitState::Committed
        } else {
            crate::terminal_diff::ShadowCommitState::TerminalPartialWrite
        };
        let (facts, _) = consume_recovery_attempt_for_test(&mut wide, wide_growth, 1, state)
            .expect("consume resize before semantic debt");
        assert_eq!(
            (facts.resize_reflow_rows, facts.semantic_rows),
            (expected_resize, expected_semantic)
        );
        assert_eq!(
            wide.transcript_commit_diagnostic().remaining_inline_rows,
            expected_remaining
        );
    }
    assert_eq!(
        wide.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Stable
    );

    let measured_flow = b"0\n1\n2\n3\n4\n5\n6\n7\n";
    let mut measured = TranscriptRuntime {
        layout: transcript_test_layout(20, 10, 8),
        ..TranscriptRuntime::default()
    };
    enter_semantic_recovery_for_test(&mut measured, measured_flow, 4, 1).expect("enter measured semantic recovery");
    let retained = measured.transcript_commit_diagnostic().remaining_inline_rows;
    assert!(retained > 1);
    measured.resize_history_row_delta = Some(2);
    let (facts, measured_offset) = consume_recovery_attempt_for_test(
        &mut measured,
        measured_flow,
        0,
        crate::terminal_diff::ShadowCommitState::Committed,
    )
    .expect("measured history rebase");
    assert!(facts.recovery_rebase);
    assert_eq!((facts.resize_reflow_rows, facts.semantic_rows), (0, retained));
    assert_eq!(measured.transcript_commit_diagnostic().remaining_inline_rows, retained);
    measured.resize_history_row_delta = None;
    let (repeated, repeated_offset) = consume_recovery_attempt_for_test(
        &mut measured,
        measured_flow,
        1,
        crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
    )
    .expect("resume semantic debt");
    assert_eq!(repeated.semantic_rows, retained);
    assert_eq!(repeated_offset, measured_offset);
    assert_eq!(
        measured.transcript_commit_diagnostic().remaining_inline_rows,
        retained - 1
    );
    consume_recovery_attempt_for_test(
        &mut measured,
        measured_flow,
        u16::try_from(retained - 1).expect("semantic debt fits"),
        crate::terminal_diff::ShadowCommitState::Committed,
    )
    .expect("settle measured semantic debt");
    assert_eq!(
        measured.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Stable
    );
}

#[test]
fn recovery_growth_and_area_movement_count_only_new_semantic_rows() {
    let attempt_flow = b"stable\nattempt\n";
    let grown_flow = b"stable\nattempt\ngrowth one\ngrowth two\n";
    let runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 10, 6),
        transcript_commit_state: TranscriptCommitState::Recovering(TranscriptRecoveryReceipt {
            accepted_visual_offset: 3,
            accepted_history_visual_offset: 3,
            attempt_visual_offset: 3,
            attempt_total_visual_rows: 10,
            materialized_visual_offset: 3,
            materialized_visual_rows: 4,
            materialized_flow_len: Some(attempt_flow.len()),
            remaining_resize_reflow_rows: 0,
            remaining_semantic_rows: 1,
            remaining_semantic_progress_rows: 1,
            remaining_unplanned_scroll_rows: 0,
            attempt_cols: 20,
            attempt_resize_history_row_delta: None,
            attempt_resize_history_committed: false,
            projection_rebase_pending: false,
            tracks_semantic_progress: true,
            flow: attempt_flow.to_vec(),
            flow_owned: true,
            presentation_resume_bytes: Vec::new(),
            presentation_pending_wrap: false,
            presentation_valid: false,
            cursor_row: 6,
            cursor_col: 1,
            document_append_committed: false,
            measured_history_origin: None,
            row_provenance: Vec::new(),
            normal_buffer_recovery_pending: false,
        }),
        ..TranscriptRuntime::default()
    };
    let source = test_source(grown_flow, 20);
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    prepared.line_visual_rows = vec![1; 12];
    prepared.selection.start_line = 9;

    let facts = runtime.plan_transcript_scroll(&prepared);
    assert!(facts.source_compatible);
    assert_eq!(facts.source_visual_offset, 3);
    assert_eq!(facts.target_visual_offset, 9);
    assert_eq!(facts.resize_reflow_rows, 0);
    assert_eq!(facts.semantic_rows, 3);
    assert_eq!(facts.planned_rows, 3);
}

#[test]
fn recovery_area_movement_stabilizes_at_the_acknowledged_semantic_endpoint() {
    #[derive(Clone, Copy)]
    enum Direction {
        Forward,
        Backward,
    }

    struct Case {
        direction: Direction,
        flow: &'static [u8],
        total_lines: usize,
        attempts: &'static [(usize, u16, u32, u32)],
        final_start_line: usize,
        final_cursor_row: u16,
        expected_offset: u32,
        expected_start_line: usize,
    }

    fn recovering_runtime() -> TranscriptRuntime {
        let stable_flow = b"stable\n";
        let attempt_flow = b"stable\nattempt\n";
        let mut runtime = TranscriptRuntime {
            layout: transcript_test_layout(20, 10, 6),
            ..TranscriptRuntime::default()
        };
        runtime.viewport.owned_top_row = 5;
        install_stable_anchor_for_test(
            &mut runtime,
            stable_flow,
            ViewportSelection {
                top_row: 5,
                bottom_row: 6,
                start_line: 0,
                last_visible_row: 6,
                ..test_selection(0)
            },
            0,
            6,
            1,
            45,
        );

        let source = test_source(attempt_flow, runtime.layout.cols());
        let mut prepared = prepared_at(&runtime, &source, 4, 6, 10);
        let facts = runtime.plan_transcript_scroll(&prepared);
        assert_eq!((facts.resize_reflow_rows, facts.semantic_rows), (0, 4));
        let scroll_plan = frame_scroll_plan::merge(
            runtime.layout.rows(),
            runtime.viewport.owned_top_row,
            3,
            u32::from(facts.planned_rows),
        );
        assert_eq!(scroll_plan.remaining_inline_advance_rows, 1);
        let mut plan = test_paint_plan(&runtime, prepared.selection);
        let mut transition = resolve_and_seal_transcript_transition_for_test(
            &mut runtime,
            &source,
            &mut prepared,
            CommittedLayoutSnapshot::from_paint_plan(plan),
            &mut plan,
            scroll_plan,
        )
        .expect("initial semantic recovery resolves");
        runtime.ack_preserved_row_release_assume_valid(scroll_plan, scroll_plan.terminal_scroll_rows);
        runtime.consume_transcript_transition(
            &mut transition,
            FrameCommitResult {
                bytes_written: 1,
                changed_cells: 1,
                full_repaint: false,
                terminal_scroll_rows_committed: scroll_plan.terminal_scroll_rows,
                scroll_commit_receipt: None,
                scroll_attribution: FrameScrollAttribution::default(),
                document_append_committed: false,
                committed_cursor_row: 6,
                committed_cursor_col: 1,
                committed_cursor_visible: true,
                shadow_state: crate::terminal_diff::ShadowCommitState::Committed,
                next_invalidation: FrameInvalidationSet::empty(),
            },
        );
        let recovery = runtime.transcript_commit_diagnostic();
        assert_eq!(recovery.state, TranscriptCommitDiagnosticState::Recovering);
        assert_eq!(recovery.visual_offset, 3);
        assert_eq!(recovery.remaining_inline_rows, 1);
        runtime
    }

    fn prepared_at(
        runtime: &TranscriptRuntime,
        source: &TranscriptPreparationSource,
        start_line: usize,
        cursor_row: u16,
        total_lines: usize,
    ) -> PreparedTranscriptSurfacePaint {
        let mut prepared = prepare_test_source_for_current_area(runtime, source);
        prepared.line_visual_rows = vec![1; total_lines];
        prepared.visible_lines.resize(
            total_lines,
            PreparedVisibleLine::Transcript {
                line_ref: TranscriptRef {
                    line_ref: LineRef { start: 0, len: 0 },
                },
            },
        );
        prepared.selection = ViewportSelection {
            top_row: runtime.viewport.owned_top_row,
            bottom_row: runtime.layout.content_bottom(),
            start_line,
            line_count: total_lines,
            last_visible_row: runtime.layout.content_bottom(),
            ..test_selection(start_line)
        };
        prepared.total_lines = total_lines;
        prepared.cursor.row = cursor_row;
        prepared.cursor.col = 1;
        prepared.cursor.replaceable_row = cursor_row;
        prepared
    }

    fn commit_attempt(
        runtime: &mut TranscriptRuntime,
        source: &TranscriptPreparationSource,
        prepared: &mut PreparedTranscriptSurfacePaint,
        accepted_rows: u16,
        shadow_state: crate::terminal_diff::ShadowCommitState,
    ) -> TranscriptTransition {
        let facts = runtime.plan_transcript_scroll(prepared);
        let scroll_plan = frame_scroll_plan::merge(
            runtime.layout.rows(),
            runtime.viewport.owned_top_row,
            0,
            u32::from(facts.planned_rows),
        );
        let mut plan = test_paint_plan(runtime, prepared.selection);
        let mut transition = resolve_and_seal_transcript_transition_for_test(
            runtime,
            source,
            prepared,
            CommittedLayoutSnapshot::from_paint_plan(plan),
            &mut plan,
            scroll_plan,
        )
        .expect("area-movement transition resolves");
        let document_append_committed = !transition.document_append.is_empty();
        let committed_cursor_row = transition.cursor_row;
        let committed_cursor_col = transition.cursor_col;
        runtime.consume_transcript_transition(
            &mut transition,
            FrameCommitResult {
                bytes_written: 1,
                changed_cells: 1,
                full_repaint: true,
                terminal_scroll_rows_committed: accepted_rows,
                scroll_commit_receipt: None,
                scroll_attribution: FrameScrollAttribution::default(),
                document_append_committed,
                committed_cursor_row,
                committed_cursor_col,
                committed_cursor_visible: true,
                shadow_state,
                next_invalidation: FrameInvalidationSet::empty(),
            },
        );
        transition
    }

    let cases = [
        Case {
            direction: Direction::Forward,
            flow: b"stable\nattempt\ngrowth one\ngrowth two\n",
            total_lines: 12,
            attempts: &[(6, 1, 4, 2), (8, 1, 5, 1)],
            final_start_line: 7,
            final_cursor_row: 5,
            expected_offset: 6,
            expected_start_line: 6,
        },
        Case {
            direction: Direction::Backward,
            flow: b"stable\nattempt\n",
            total_lines: 10,
            attempts: &[(8, 0, 3, 1), (2, 0, 3, 1)],
            final_start_line: 2,
            final_cursor_row: 2,
            expected_offset: 4,
            expected_start_line: 4,
        },
    ];

    for case in cases {
        let mut runtime = recovering_runtime();
        let source = test_source(case.flow, runtime.layout.cols());

        for &(start_line, accepted_rows, expected_offset, expected_remaining) in case.attempts {
            let mut prepared = prepared_at(&runtime, &source, start_line, 6, case.total_lines);
            let facts = runtime.plan_transcript_scroll(&prepared);
            assert_eq!(facts.resize_reflow_rows, 0);
            assert!(facts.semantic_rows > 0);
            commit_attempt(
                &mut runtime,
                &source,
                &mut prepared,
                accepted_rows,
                crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
            );
            let recovery = runtime.transcript_commit_diagnostic();
            assert_eq!(recovery.state, TranscriptCommitDiagnosticState::Recovering);
            assert_eq!(recovery.visual_offset, expected_offset);
            assert_eq!(recovery.remaining_inline_rows, expected_remaining);
        }

        let mut final_prepared = prepared_at(
            &runtime,
            &source,
            case.final_start_line,
            case.final_cursor_row,
            case.total_lines,
        );
        let final_facts = runtime.plan_transcript_scroll(&final_prepared);
        assert_eq!(final_facts.resize_reflow_rows, 0);
        assert_eq!(final_facts.semantic_rows, 1);
        let final_transition = commit_attempt(
            &mut runtime,
            &source,
            &mut final_prepared,
            1,
            crate::terminal_diff::ShadowCommitState::Committed,
        );

        assert_eq!(final_transition.visual_offset, case.expected_offset);
        assert_eq!(final_transition.selection.start_line, case.expected_start_line);
        assert_eq!((final_transition.cursor_row, final_transition.cursor_col), (6, 1));
        let settled = runtime.transcript_commit_diagnostic();
        assert_eq!(settled.state, TranscriptCommitDiagnosticState::Stable);
        assert_eq!(settled.visual_offset, case.expected_offset);
        let projection = runtime
            .stable_transcript_projection_for_flow(case.flow)
            .expect("acknowledged endpoint becomes stable");
        assert_eq!(projection.selection.start_line, case.expected_start_line);
        assert_eq!(projection.occupied_last_row, 6);
        let TranscriptCommitState::Stable(anchor) = &runtime.transcript_commit_state else {
            panic!("acknowledged endpoint must establish a stable anchor");
        };
        assert_eq!((anchor.cursor_row, anchor.cursor_col), (6, 1));
        if matches!(case.direction, Direction::Forward) {
            assert_eq!(runtime.plan_transcript_scroll(&final_prepared).planned_rows, 0);
        }
    }
}

#[test]
fn same_width_footer_reflow_retains_one_coherent_stable_anchor() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(120, 34, 30),
        ..TranscriptRuntime::default()
    };
    install_stable_anchor_for_test(&mut runtime, b"stable-flow", test_selection(88), 368, 19, 120, 1);

    let mut source = test_source(b"stable-flow", 120);
    source.preview.natural_visual_rows = 30;
    source.replaceable_row = 30;
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    prepared.bytes = b"stable-flow".to_vec();
    prepared.selection = test_selection(85);
    prepared.cursor.row = 30;
    prepared.cursor.col = 120;
    prepared.cursor.replaceable_row = 30;
    prepared.line_visual_rows = vec![4; 100];
    prepared.line_visual_rows[..17].fill(5);
    prepared.line_visual_rows[87] = 3;

    assert_eq!(runtime.plan_transcript_scroll(&prepared).planned_rows, 0);
    let mut plan = test_paint_plan(&runtime, prepared.selection);
    let scroll_plan = FrameScrollPlan::none(runtime.layout.rows(), runtime.viewport.owned_top_row);
    let target_layout = CommittedLayoutSnapshot::from_paint_plan(plan);
    let scroll_facts = runtime
        .prepare_transcript_scroll_facts_for_frame(&source, &mut prepared, false, false)
        .expect("same-width footer facts");
    let resolved = runtime
        .resolve_transcript_transition_target_for_frame(
            &source,
            &mut prepared,
            target_layout,
            scroll_plan,
            scroll_facts,
            TranscriptTargetConditions::default(),
        )
        .expect("same-width footer target");

    assert_eq!(prepared.selection.start_line, 85);
    assert_eq!(prepared.cursor.row, 30);
    assert_eq!(resolved.selection().start_line, 88);
    assert_eq!(resolved.cursor_row(), 19);
    assert!(matches!(
        resolved.body_disposition(),
        TranscriptBodyDisposition::Retain(_)
    ));
    resolved.apply_to_paint_plan(&mut plan);
    let mut transition = runtime
        .seal_transcript_transition(&source, &prepared, &plan, resolved)
        .expect("same-width footer transition");
    assert_eq!(
        (
            transition.selection.start_line,
            transition.visual_offset,
            transition.cursor_row,
            transition.cursor_col,
        ),
        (88, 368, 19, 120)
    );
    assert_eq!(
        (transition.materialized.cursor_row, transition.materialized.cursor_col,),
        (30, 120)
    );

    runtime.consume_transcript_transition(
        &mut transition,
        FrameCommitResult {
            bytes_written: 0,
            changed_cells: 0,
            full_repaint: false,
            terminal_scroll_rows_committed: 0,
            scroll_commit_receipt: None,
            scroll_attribution: FrameScrollAttribution::default(),
            document_append_committed: false,
            committed_cursor_row: 19,
            committed_cursor_col: 120,
            committed_cursor_visible: true,
            shadow_state: crate::terminal_diff::ShadowCommitState::Committed,
            next_invalidation: FrameInvalidationSet::empty(),
        },
    );

    let diagnostic = runtime.transcript_commit_diagnostic();
    assert_eq!(diagnostic.state, TranscriptCommitDiagnosticState::Stable);
    assert_eq!(diagnostic.stable_start_line, Some(88));
    assert_eq!(diagnostic.visual_offset, 368);
    assert!(runtime.stable_transcript_projection_for_flow(b"stable-flow").is_some());
    let TranscriptCommitState::Stable(stable) = &runtime.transcript_commit_state else {
        panic!("coherent stable anchor");
    };
    assert_eq!((stable.cursor_row, stable.cursor_col), (19, 120));
}

#[test]
fn attempted_source_projections_leave_runtime_and_commit_state_unchanged() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(40, 12, 8),
        ..TranscriptRuntime::default()
    };
    runtime.viewport.owned_top_row = 1;
    runtime.viewport.viewport_top_row = 1;
    runtime.viewport.pending_scroll_compact = true;
    runtime.store.last_rendered_cols = 17;
    runtime.store.replaceable_last_line = true;
    runtime.store.replaceable_row = 7;
    runtime.store.replaceable_start = 2;
    let entry_id = runtime.write_transcript(b"alpha\nbeta\ngamma\ndelta\nepsilon\nzeta\neta\ntheta\n", true);
    runtime
        .store
        .command
        .folded_command_blocks
        .push(crate::command_output_runtime::FoldedCommandBlock {
            summary_transcript_index: 777,
            summary_entry_id: Some(entry_id),
            lines: Vec::new(),
        });
    runtime.paint_trace.transcript_initialized = true;
    runtime.paint_trace.transcript_top = 9;
    runtime.paint_trace.transcript_bottom = 10;
    runtime.paint_trace.transcript_start_line = 42;
    runtime.paint_trace.transcript_total_lines = 43;
    runtime.paint_trace.transcript_visible_rows = 2;
    runtime.paint_trace.transcript_partial_skip_rows = 1;
    runtime.paint_trace.transcript_entries = 99;
    runtime.paint_trace.transcript_log_frame = true;
    let flow = runtime.store.transcript.clone();
    install_stable_anchor_for_test(&mut runtime, &flow, test_selection(2), 2, 6, 1, 9);

    let transcript = runtime.store.transcript.clone();
    let entries = runtime.entries().to_vec();
    let folded = runtime.store.command.folded_command_blocks.clone();
    let paint_trace = runtime.paint_trace;
    let commit = runtime.transcript_commit_diagnostic();
    let cursor = (runtime.store.cursor_row, runtime.store.cursor_col);
    let replaceable = (
        runtime.store.replaceable_last_line,
        runtime.store.replaceable_row,
        runtime.store.replaceable_start,
    );
    let layout_cache = (
        runtime.store.last_rendered_cols,
        runtime.viewport.pending_scroll_compact,
    );

    let source = runtime.prepare_transcript_source(Some(entry_id));
    let _collapsed =
        runtime.prepare_transcript_surface_paint_from_source_for_area(&source, FrameRect { top: 4, bottom: 3 });
    let compact =
        runtime.prepare_transcript_surface_paint_from_source_for_area(&source, FrameRect { top: 1, bottom: 2 });
    let expanded =
        runtime.prepare_transcript_surface_paint_from_source_for_area(&source, FrameRect { top: 1, bottom: 8 });
    let _ = runtime.plan_transcript_scroll(&compact);
    let _ = runtime.plan_transcript_scroll(&expanded);

    assert_eq!(runtime.store.transcript, transcript);
    assert_eq!(runtime.entries(), entries);
    assert_eq!(runtime.store.command.folded_command_blocks.len(), folded.len());
    assert_eq!(
        runtime.store.command.folded_command_blocks[0].summary_transcript_index,
        folded[0].summary_transcript_index
    );
    assert_eq!(
        runtime.store.command.folded_command_blocks[0].summary_entry_id,
        folded[0].summary_entry_id
    );
    assert_eq!(
        runtime.store.command.folded_command_blocks[0].lines.len(),
        folded[0].lines.len()
    );
    assert_eq!(runtime.paint_trace, paint_trace);
    assert_eq!(runtime.transcript_commit_diagnostic(), commit);
    assert_eq!((runtime.store.cursor_row, runtime.store.cursor_col), cursor);
    assert_eq!(
        (
            runtime.store.replaceable_last_line,
            runtime.store.replaceable_row,
            runtime.store.replaceable_start,
        ),
        replaceable
    );
    assert_eq!(
        (
            runtime.store.last_rendered_cols,
            runtime.viewport.pending_scroll_compact,
        ),
        layout_cache
    );
}

#[test]
fn recorded_append_family_preserves_a_capped_canonical_anchor_without_pruning() {
    #[derive(Clone, Copy)]
    enum Mutation {
        AssistantStream,
        UserPrompt,
        RawTranscript,
    }

    for mutation in [Mutation::AssistantStream, Mutation::UserPrompt, Mutation::RawTranscript] {
        let mut runtime = TranscriptRuntime {
            layout: transcript_test_layout(48, 12, 8),
            store: TranscriptStore::new(64, usize::MAX),
            ..TranscriptRuntime::default()
        };
        let long_tail = make_long_paste_prompt(40);
        runtime
            .write_user_prompt_card(UserTurn::new(long_tail), false, &[])
            .expect("record long prompt");
        let committed_source = runtime.prepare_transcript_source(None);
        assert!(committed_source.recorded_entries_authoritative);
        assert!(committed_source.bytes.len() > runtime.store.transcript.len());
        let committed_cursor = (runtime.store.cursor_row, runtime.store.cursor_col);
        install_stable_anchor_for_test(
            &mut runtime,
            &committed_source.bytes,
            test_selection(0),
            0,
            committed_cursor.0,
            committed_cursor.1,
            1,
        );
        let committed = runtime.transcript_commit_diagnostic();

        match mutation {
            Mutation::AssistantStream => {
                let chunk = b"trimmed assistant tail";
                runtime.store.max_retained_transcript_bytes = runtime
                    .store
                    .retained_structured_bytes()
                    .saturating_add(chunk.len() - 1);
                let assistant = runtime.stream_assistant_chunk(chunk);
                assert_eq!(
                    runtime
                        .lookup_assistant_segments(assistant)
                        .expect("assistant segments")
                        .text,
                    chunk[1..]
                );
            }
            Mutation::UserPrompt => {
                runtime
                    .write_user_prompt_card(UserTurn::new("run the prepared two commands"), true, &[])
                    .expect("record user prompt");
            }
            Mutation::RawTranscript => {
                runtime.write_transcript_classified(
                    b"permission accepted\ncommand starting\n",
                    true,
                    RawEntryClass::SubagentStatus,
                );
            }
        }

        assert_eq!(runtime.transcript_commit_diagnostic(), committed);
        let appended = runtime.prepare_transcript_source(None);
        assert!(appended.bytes.starts_with(&committed_source.bytes));
        assert_eq!(
            appended
                .bytes
                .windows(b"LONG_PASTE_FIRST_MARKER".len())
                .filter(|window| *window == b"LONG_PASTE_FIRST_MARKER")
                .count(),
            1
        );
        assert_eq!(
            appended
                .bytes
                .windows(b"LONG_PASTE_LAST_MARKER".len())
                .filter(|window| *window == b"LONG_PASTE_LAST_MARKER")
                .count(),
            1
        );
    }
}

#[test]
fn assistant_retention_rebases_committed_source_without_publishing_the_append() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 10, 6),
        ..TranscriptRuntime::default()
    };
    runtime.stream_assistant_chunk(b"old-row-00\nold-row-01\nold-row-02\nold-row-03\nold-row-04\nold-row-05\n");
    let mut committed = prepare_retention_source(&runtime);
    committed.ensure_line_index();
    install_stable_anchor_for_test(&mut runtime, &committed.bytes, test_selection(0), 0, 1, 1, 1);
    runtime.committed_retention_identity = RetentionIdentity::capture(&runtime, &committed);
    let append = b"UNPAINTED-APPEND\n";
    runtime.store.max_retained_transcript_bytes = runtime
        .store
        .retained_structured_bytes()
        .saturating_add(append.len())
        .saturating_sub(b"old-row-00\n".len());

    runtime.stream_assistant_chunk(append);

    let TranscriptCommitState::Stable(anchor) = &runtime.transcript_commit_state else {
        panic!("retention should preserve a rebased stable anchor");
    };
    assert!(!contains_bytes(&anchor.flow, b"UNPAINTED-APPEND"));
    assert!(!contains_bytes(&anchor.flow, b"old-row-00"));
    assert!(contains_bytes(&anchor.flow, b"old-row-05"));
}

#[test]
fn recorded_append_family_invalidates_an_anchor_when_retention_prunes_its_source() {
    #[derive(Clone, Copy)]
    enum Mutation {
        UserPrompt,
        RawTranscript,
    }

    for mutation in [Mutation::UserPrompt, Mutation::RawTranscript] {
        let mut runtime = TranscriptRuntime {
            layout: transcript_test_layout(40, 8, 4),
            ..TranscriptRuntime::default()
        };
        runtime.append_raw_transcript_entry_classified(b"anchored transcript\n", RawEntryClass::SubagentStatus);
        let committed_source = runtime.prepare_transcript_source(None);
        install_stable_anchor_for_test(&mut runtime, &committed_source.bytes, test_selection(0), 0, 4, 1, 1);

        let retained = match mutation {
            Mutation::UserPrompt => b"retained prompt".as_slice(),
            Mutation::RawTranscript => b"permission accepted\n".as_slice(),
        };
        runtime.store.max_retained_transcript_bytes = retained.len();
        let expected_retained_text = match mutation {
            Mutation::UserPrompt => retained,
            Mutation::RawTranscript => b"permission accepted".as_slice(),
        };
        match mutation {
            Mutation::UserPrompt => {
                runtime
                    .write_user_prompt_card(UserTurn::new(String::from_utf8_lossy(retained).into_owned()), true, &[])
                    .expect("record retained prompt");
            }
            Mutation::RawTranscript => {
                runtime.write_transcript_classified(retained, true, RawEntryClass::SubagentStatus);
            }
        }

        assert_eq!(
            runtime.transcript_commit_diagnostic().state,
            TranscriptCommitDiagnosticState::Invalid
        );
        let source = runtime.prepare_transcript_source(None);
        assert!(!contains_bytes(&source.bytes, b"anchored transcript"));
        assert!(
            contains_bytes(&source.bytes, expected_retained_text),
            "retained bytes missing from {:?}",
            String::from_utf8_lossy(&source.bytes)
        );
    }
}

#[test]
fn user_prompt_append_keeps_same_epoch_recovery_after_a_non_prefix_rewrite() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(24, 10, 6),
        ..TranscriptRuntime::default()
    };
    runtime.stream_assistant_chunk(b"alpha beta gamma delta epsilon zeta eta theta");
    let committed_flow = runtime.store.transcript.clone();
    let committed_cursor = (runtime.store.cursor_row, runtime.store.cursor_col);
    install_stable_anchor_for_test(
        &mut runtime,
        &committed_flow,
        test_selection(0),
        0,
        committed_cursor.0,
        committed_cursor.1,
        1,
    );

    runtime.append_semantic_notice(SemanticNotice::new(
        "response",
        NoticeTone::Cancelled,
        "Interrupted by user",
    ));
    let TranscriptCommitState::Stable(anchor) = &runtime.transcript_commit_state else {
        panic!("same-epoch rewrite retains stable anchor");
    };
    assert!(anchor.normal_buffer_recovery_pending);

    runtime
        .write_user_prompt_card(UserTurn::new("queued prompt"), true, &[])
        .expect("record queued prompt");
    let TranscriptCommitState::Stable(anchor) = &runtime.transcript_commit_state else {
        panic!("prompt append retains recovery anchor");
    };
    assert!(anchor.normal_buffer_recovery_pending);
    let source = runtime.prepare_transcript_source(None);
    assert_eq!(
        source
            .bytes
            .windows(b"queued prompt".len())
            .filter(|window| *window == b"queued prompt")
            .count(),
        1
    );
}

#[test]
fn theme_retint_preserves_canonical_anchor_geometry_and_retention() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(48, 12, 8),
        store: TranscriptStore::new(64, usize::MAX),
        ..TranscriptRuntime::default()
    };
    let long_tail = make_long_paste_prompt(40);
    runtime.append_raw_transcript_entry_classified(long_tail.as_bytes(), RawEntryClass::SubagentStatus);
    runtime.append_raw_transcript_entry_classified(
        b"\x1b[38;5;252mRETINT_THEME_MARKER\x1b[39m\n",
        RawEntryClass::SubagentStatus,
    );
    let committed_source = runtime.prepare_transcript_source(None);
    let committed_prepared = runtime.prepare_transcript_surface_paint_for_area(FrameRect {
        top: runtime.viewport.owned_top_row,
        bottom: runtime.layout.content_bottom(),
    });
    install_stable_anchor_for_test(
        &mut runtime,
        &committed_source.bytes,
        committed_prepared.selection,
        0,
        committed_prepared.cursor.row,
        committed_prepared.cursor.col,
        1,
    );
    let committed = runtime.transcript_commit_diagnostic();

    runtime
        .retint_entries_for_theme(
            &trogonai_harness_text::theme::Theme::trogonai_dark(),
            &trogonai_harness_text::theme::Theme::trogonai_light(),
        )
        .expect("dark-to-light retint");

    assert_eq!(runtime.transcript_commit_diagnostic(), committed);
    let retinted_source = runtime.prepare_transcript_source(None);
    assert!(contains_bytes(
        &retinted_source.bytes,
        b"\x1b[38;5;238mRETINT_THEME_MARKER"
    ));
    assert!(
        byte_position(&retinted_source.bytes, b"LONG_PASTE_FIRST_MARKER")
            < byte_position(&retinted_source.bytes, b"LONG_PASTE_LAST_MARKER")
    );
    assert!(
        byte_position(&retinted_source.bytes, b"LONG_PASTE_LAST_MARKER")
            < byte_position(&retinted_source.bytes, b"RETINT_THEME_MARKER")
    );
    let retinted_prepared = runtime.prepare_transcript_surface_paint_for_area(FrameRect {
        top: runtime.viewport.owned_top_row,
        bottom: runtime.layout.content_bottom(),
    });
    assert_eq!(retinted_prepared.selection, committed_prepared.selection);
    assert_eq!(retinted_prepared.line_visual_rows, committed_prepared.line_visual_rows);
    assert_eq!(
        (retinted_prepared.cursor.row, retinted_prepared.cursor.col),
        (committed_prepared.cursor.row, committed_prepared.cursor.col)
    );

    let retinted_bytes = retinted_source.bytes;
    let retinted_commit = runtime.transcript_commit_diagnostic();
    runtime
        .retint_entries_for_theme(
            &trogonai_harness_text::theme::Theme::trogonai_light(),
            &trogonai_harness_text::theme::Theme::trogonai_light(),
        )
        .expect("same-theme retint is a no-op");
    assert_eq!(runtime.prepare_transcript_source(None).bytes, retinted_bytes);
    assert_eq!(runtime.transcript_commit_diagnostic(), retinted_commit);

    let mut reverse = TranscriptRuntime {
        layout: transcript_test_layout(48, 12, 8),
        ..TranscriptRuntime::default()
    };
    reverse.append_raw_transcript_entry_classified(b"OLDER_RETINT_ENTRY\n", RawEntryClass::SubagentStatus);
    reverse.append_raw_transcript_entry_classified(
        b"\x1b[38;5;238mRETINT_GROWTH_MARKER\x1b[39m\n",
        RawEntryClass::SubagentStatus,
    );
    reverse.store.max_retained_transcript_bytes = reverse.store.retained_structured_bytes();
    let reverse_source = reverse.prepare_transcript_source(None);
    install_stable_anchor_for_test(&mut reverse, &reverse_source.bytes, test_selection(0), 0, 4, 1, 1);
    reverse
        .retint_entries_for_theme(
            &trogonai_harness_text::theme::Theme::trogonai_light(),
            &trogonai_harness_text::theme::Theme::trogonai_dark(),
        )
        .expect("light-to-dark retint");
    assert_eq!(
        reverse.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Stable
    );
    assert!(reverse.store.retained_structured_bytes() <= reverse.store.max_retained_transcript_bytes);
    let reverse_source = reverse.prepare_transcript_source(None);
    assert!(contains_bytes(
        &reverse_source.bytes,
        b"\x1b[38;5;252mRETINT_GROWTH_MARKER"
    ));
    assert!(contains_bytes(&reverse_source.bytes, b"OLDER_RETINT_ENTRY"));
}

#[test]
fn recovery_consumes_resize_debt_before_semantic_debt() {
    let flow = b"stable\nbase\ngrowth one\ngrowth two\n";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        transcript_commit_state: TranscriptCommitState::Recovering(TranscriptRecoveryReceipt {
            accepted_visual_offset: 0,
            accepted_history_visual_offset: 0,
            attempt_visual_offset: 0,
            attempt_total_visual_rows: 2,
            materialized_visual_offset: 0,
            materialized_visual_rows: 2,
            materialized_flow_len: Some(b"stable\nbase\n".len()),
            remaining_resize_reflow_rows: 2,
            remaining_semantic_rows: 2,
            remaining_semantic_progress_rows: 2,
            remaining_unplanned_scroll_rows: 0,
            attempt_cols: 20,
            attempt_resize_history_row_delta: None,
            attempt_resize_history_committed: false,
            projection_rebase_pending: false,
            tracks_semantic_progress: true,
            flow: b"stable\nbase\n".to_vec(),
            flow_owned: true,
            presentation_resume_bytes: Vec::new(),
            presentation_pending_wrap: false,
            presentation_valid: false,
            cursor_row: 2,
            cursor_col: 1,
            document_append_committed: false,
            measured_history_origin: None,
            row_provenance: Vec::new(),
            normal_buffer_recovery_pending: false,
        }),
        ..TranscriptRuntime::default()
    };
    let source = test_source(flow, 20);
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    prepared.line_visual_rows = vec![1; 4];
    let facts = runtime.plan_transcript_scroll(&prepared);
    assert_eq!((facts.resize_reflow_rows, facts.semantic_rows), (2, 4));

    let scroll_plan = frame_scroll_plan::merge(runtime.layout.rows(), 1, 0, u32::from(facts.planned_rows));
    let mut plan = test_paint_plan(&runtime, prepared.selection);
    let mut transition = resolve_and_seal_transcript_transition_for_test(
        &mut runtime,
        &source,
        &mut prepared,
        CommittedLayoutSnapshot::from_paint_plan(plan),
        &mut plan,
        scroll_plan,
    )
    .expect("transition resolves");
    runtime.consume_transcript_transition(
        &mut transition,
        FrameCommitResult {
            bytes_written: 1,
            changed_cells: 1,
            full_repaint: true,
            terminal_scroll_rows_committed: 2,
            scroll_commit_receipt: None,
            scroll_attribution: FrameScrollAttribution::default(),
            document_append_committed: false,
            committed_cursor_row: 2,
            committed_cursor_col: 1,
            committed_cursor_visible: true,
            shadow_state: crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
            next_invalidation: FrameInvalidationSet::empty(),
        },
    );
    let TranscriptCommitState::Recovering(receipt) = &runtime.transcript_commit_state else {
        panic!("partial write retains recovery debt");
    };
    assert_eq!(receipt.remaining_resize_reflow_rows, 0);
    assert!(receipt.remaining_semantic_rows > 0);
}

#[test]
fn committed_cleanup_keeps_fallback_resize_debt_until_materialized() {
    let flow = b"stable\nbase\n";
    let mut receipt = recovery_receipt(flow, 1, 0);
    receipt.projection_rebase_pending = true;
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        transcript_commit_state: TranscriptCommitState::Recovering(receipt),
        ..TranscriptRuntime::default()
    };
    let source = test_source(flow, runtime.layout.cols());
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    let facts = runtime.plan_transcript_scroll(&prepared);
    assert!(facts.recovery_rebase);
    assert_eq!(
        (facts.resize_reflow_rows, facts.semantic_rows, facts.planned_rows,),
        (1, 0, 1)
    );

    commit_prepared_accepting_for_test(
        &mut runtime,
        &source,
        &mut prepared,
        0,
        crate::terminal_diff::ShadowCommitState::Committed,
    )
    .expect("committed cleanup retains unmaterialized debt");
    let recovery = runtime.transcript_commit_diagnostic();
    assert_eq!(recovery.state, TranscriptCommitDiagnosticState::Recovering);
    assert_eq!(recovery.remaining_inline_rows, 1);

    let mut complete = prepare_test_source_for_current_area(&runtime, &source);
    let complete_facts = runtime.plan_transcript_scroll(&complete);
    assert_eq!(
        (
            complete_facts.resize_reflow_rows,
            complete_facts.semantic_rows,
            complete_facts.planned_rows,
        ),
        (1, 0, 1)
    );
    commit_prepared_accepting_for_test(
        &mut runtime,
        &source,
        &mut complete,
        1,
        crate::terminal_diff::ShadowCommitState::Committed,
    )
    .expect("materialized fallback debt settles");
    assert_eq!(
        runtime.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Stable
    );
}

#[test]
fn incompatible_partial_recovery_stays_on_the_rebase_path() {
    let attempt_flow = b"stable\nattempt\n";
    let replacement_flow = b"replacement\n";
    let grown_replacement_flow = b"replacement\ngrowth\n";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 10, 6),
        transcript_commit_state: TranscriptCommitState::Recovering(recovery_receipt(attempt_flow, 0, 1)),
        ..TranscriptRuntime::default()
    };

    let replacement_source = test_source(replacement_flow, runtime.layout.cols());
    let mut replacement = prepare_test_source_for_current_area(&runtime, &replacement_source);
    let replacement_facts = runtime.plan_transcript_scroll(&replacement);
    assert!(!replacement_facts.source_compatible);
    assert!(replacement_facts.recovery_rebase);
    assert_eq!(replacement_facts.planned_rows, 0);
    commit_prepared_accepting_for_test(
        &mut runtime,
        &replacement_source,
        &mut replacement,
        0,
        crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
    )
    .expect("partial incompatible repaint remains recoverable");
    assert_eq!(
        runtime.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Recovering
    );

    let grown_source = test_source(grown_replacement_flow, runtime.layout.cols());
    let grown = prepare_test_source_for_current_area(&runtime, &grown_source);
    let grown_facts = runtime.plan_transcript_scroll(&grown);
    assert!(grown_facts.source_compatible);
    assert!(grown_facts.recovery_rebase);
    assert_eq!(
        (
            grown_facts.resize_reflow_rows,
            grown_facts.semantic_rows,
            grown_facts.planned_rows,
        ),
        (0, 0, 0)
    );
}

#[test]
fn structured_rewrites_and_retention_drop_old_semantic_debt_only() {
    let stable_flow = b"stable\nbase\n";
    let old_flow = b"stable\nbase\nold growth\n";
    let replacement_flow = b"stable\nbase\nreplacement\n";

    let mut rewritten = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        transcript_commit_state: TranscriptCommitState::Recovering(recovery_receipt(old_flow, 2, 3)),
        ..TranscriptRuntime::default()
    };
    rewritten.reconcile_transcript_commit_source_with_rewrite_mode(
        replacement_flow,
        false,
        "structured replacement",
        TranscriptSourceRewriteMode::PreserveSameEpoch,
    );
    let TranscriptCommitState::Recovering(rewrite_receipt) = &rewritten.transcript_commit_state else {
        panic!("structured replacement must retain recovery");
    };
    assert_eq!(rewrite_receipt.remaining_resize_reflow_rows, 2);
    assert_eq!(rewrite_receipt.remaining_semantic_rows, 0);
    assert!(rewrite_receipt.projection_rebase_pending);
    assert!(!rewrite_receipt.tracks_semantic_progress);
    let replacement_source = test_source(replacement_flow, rewritten.layout.cols());
    let replacement = prepare_test_source_for_current_area(&rewritten, &replacement_source);
    let replacement_facts = rewritten.plan_transcript_scroll(&replacement);
    assert!(!replacement_facts.source_compatible);
    assert!(replacement_facts.recovery_rebase);
    assert_eq!(
        (
            replacement_facts.resize_reflow_rows,
            replacement_facts.semantic_rows,
            replacement_facts.planned_rows,
        ),
        (2, 0, 2)
    );

    let mut retained = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        transcript_commit_state: TranscriptCommitState::Recovering(recovery_receipt(stable_flow, 2, 0)),
        ..TranscriptRuntime::default()
    };
    retained.append_raw_transcript_entry(b"stable\n");
    retained.append_raw_transcript_entry(b"base\n");
    retained.store.max_retained_transcript_bytes = b"base\n".len();
    retained.enforce_structured_retention(None);
    assert_eq!(retained.store.transcript, b"base\n");
    let retention_diagnostic = retained.transcript_commit_diagnostic();
    assert_eq!(retention_diagnostic.state, TranscriptCommitDiagnosticState::Recovering);
    assert_eq!(retention_diagnostic.remaining_inline_rows, 2);
    let retained_source = retained.prepare_transcript_source(None);
    let retained_prepared = prepare_test_source_for_current_area(&retained, &retained_source);
    let retention_facts = retained.plan_transcript_scroll(&retained_prepared);
    assert!(!retention_facts.source_compatible);
    assert!(retention_facts.recovery_rebase);
    assert_eq!(
        (
            retention_facts.resize_reflow_rows,
            retention_facts.semantic_rows,
            retention_facts.planned_rows,
        ),
        (2, 0, 2)
    );
}

#[test]
fn catch_up_release_materializes_history_before_a_larger_finality_hold() {
    let committed_flow = b"row-00\nrow-01\nrow-02\nrow-03\nrow-04\nrow-05\nrow-06\nrow-07\n";
    let target_flow = b"row-00\nrow-01\nrow-02\nrow-03\nrow-04\nrow-05\nrow-06\nrow-07\nrow-08\nrow-09\nrow-10\nrow-11\nrow-12\nrow-13\n";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };
    let committed_source = test_source(committed_flow, runtime.layout.cols());
    let committed = prepare_test_source_for_current_area(&runtime, &committed_source);
    install_stable_anchor_for_test(
        &mut runtime,
        committed_flow,
        committed.selection,
        committed.source_visual_offset(),
        committed.cursor.row,
        committed.cursor.col,
        1,
    );
    let TranscriptCommitState::Stable(anchor) = &mut runtime.transcript_commit_state else {
        panic!("stable anchor");
    };
    anchor.history_visual_offset = 0;
    anchor.history_catchup_pending = true;

    let mut source = test_source(target_flow, runtime.layout.cols());
    source.finality.mutation_pin_start = Some(b"row-00\nrow-01\nrow-02\n".len());
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    let facts = runtime.plan_transcript_scroll(&prepared);
    assert!(facts.source_compatible);
    assert_eq!(facts.semantic_rows, 3);
    assert!(facts.target_visual_offset - facts.source_visual_offset > facts.semantic_rows);
    assert!(facts.finality_hold);

    let scroll_plan = frame_scroll_plan::merge(
        runtime.layout.rows(),
        runtime.viewport.owned_top_row,
        0,
        u32::from(facts.planned_rows),
    );
    let mut plan = test_paint_plan(&runtime, prepared.selection);
    let transition = resolve_and_seal_transcript_transition_for_test(
        &mut runtime,
        &source,
        &mut prepared,
        CommittedLayoutSnapshot::from_paint_plan(plan),
        &mut plan,
        scroll_plan,
    )
    .expect("history release transition");

    assert_eq!(transition.document_append.bytes, b"row-00\r\nrow-01\r\nrow-02\r\n");
    assert_eq!(transition.document_append.clear, FrameDocumentAppendClear::Rows(3));
}

#[test]
fn partial_finality_release_bounds_append_before_the_withheld_viewport() {
    let committed_flow = b"row-00\nrow-01\nrow-02\nrow-03\nrow-04\nrow-05\nrow-06\nrow-07\n";
    let target_flow = b"row-00\nrow-01\nrow-02\nrow-03\nrow-04\nrow-05\nrow-06\nrow-07\nrow-08\nrow-09\nrow-10\nrow-11\nrow-12\nrow-13\n";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };
    let committed_source = test_source(committed_flow, runtime.layout.cols());
    let committed = prepare_test_source_for_current_area(&runtime, &committed_source);
    install_stable_anchor_for_test(
        &mut runtime,
        committed_flow,
        committed.selection,
        committed.source_visual_offset(),
        committed.cursor.row,
        committed.cursor.col,
        1,
    );
    let TranscriptCommitState::Stable(anchor) = &mut runtime.transcript_commit_state else {
        panic!("stable anchor");
    };
    anchor.total_visual_rows = 8;

    let mut source = test_source(target_flow, runtime.layout.cols());
    source.finality.mutation_pin_start = Some(b"row-00\nrow-01\nrow-02\nrow-03\nrow-04\n".len());
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    let facts = runtime.plan_transcript_scroll(&prepared);
    assert!(facts.source_compatible);
    assert_eq!(facts.source_visual_offset, 4);
    assert_eq!(facts.target_visual_offset, 10);
    assert_eq!(facts.semantic_rows, 1);
    assert_eq!(facts.planned_rows, 1);
    assert!(facts.finality_hold);

    let scroll_plan = frame_scroll_plan::merge(
        runtime.layout.rows(),
        runtime.viewport.owned_top_row,
        0,
        u32::from(facts.planned_rows),
    );
    let mut plan = test_paint_plan(&runtime, prepared.selection);
    let transition = resolve_and_seal_transcript_transition_for_test(
        &mut runtime,
        &source,
        &mut prepared,
        CommittedLayoutSnapshot::from_paint_plan(plan),
        &mut plan,
        scroll_plan,
    )
    .expect("bounded finality transition");

    assert_eq!(transition.document_append.bytes, b"row-08\r\n");
    assert_eq!(transition.visual_offset, 10);
    assert_eq!(transition.history_visual_offset, 5);
}

#[test]
fn finality_floor_bounds_stable_and_recovery_growth() {
    let committed_flow = b"row-00\nrow-01\nrow-02\nrow-03\nrow-04\nrow-05\nrow-06\nrow-07\n";
    let target_flow =
        b"row-00\nrow-01\nrow-02\nrow-03\nrow-04\nrow-05\nrow-06\nrow-07\nrow-08\nrow-09\nrow-10\nrow-11\n";
    let floor = b"row-00\nrow-01\nrow-02\nrow-03\n".len();
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };
    let committed_source = test_source(committed_flow, 20);
    let committed = prepare_test_source_for_current_area(&runtime, &committed_source);
    install_stable_anchor_for_test(
        &mut runtime,
        committed_flow,
        committed.selection,
        committed.source_visual_offset(),
        committed.cursor.row,
        committed.cursor.col,
        1,
    );

    let mut source = test_source(target_flow, 20);
    source.finality.mutation_pin_start = Some(floor);
    let prepared = prepare_test_source_for_current_area(&runtime, &source);
    let stable_facts = runtime.plan_transcript_scroll(&prepared);
    assert!(stable_facts.finality_hold);
    assert_eq!(stable_facts.semantic_rows, 0);

    runtime.transcript_commit_state = TranscriptCommitState::Recovering(TranscriptRecoveryReceipt {
        accepted_visual_offset: 4,
        accepted_history_visual_offset: 4,
        attempt_visual_offset: 4,
        attempt_total_visual_rows: 8,
        materialized_visual_offset: 4,
        materialized_visual_rows: 4,
        materialized_flow_len: Some(committed_flow.len()),
        remaining_resize_reflow_rows: 0,
        remaining_semantic_rows: 0,
        remaining_semantic_progress_rows: 0,
        remaining_unplanned_scroll_rows: 0,
        attempt_cols: 20,
        attempt_resize_history_row_delta: None,
        attempt_resize_history_committed: false,
        projection_rebase_pending: false,
        tracks_semantic_progress: true,
        flow: committed_flow.to_vec(),
        flow_owned: true,
        presentation_resume_bytes: Vec::new(),
        presentation_pending_wrap: false,
        presentation_valid: false,
        cursor_row: 4,
        cursor_col: 1,
        document_append_committed: false,
        measured_history_origin: None,
        row_provenance: Vec::new(),
        normal_buffer_recovery_pending: false,
    });
    let recovery_facts = runtime.plan_transcript_scroll(&prepared);
    assert!(recovery_facts.source_compatible);
    assert_eq!(recovery_facts.semantic_rows, 0);
    assert_eq!(recovery_facts.semantic_progress_rows, 0);
    assert_eq!(recovery_facts.planned_rows, 0);
}

#[test]
fn pending_notice_replacement_holds_release_until_replacement_settles() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(24, 10, 4),
        ..TranscriptRuntime::default()
    };
    for index in 0..4 {
        runtime.append_raw_transcript_entry(format!("history {index:02}\n").as_bytes());
    }
    let mut source = runtime.prepare_transcript_source(None);
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    commit_prepared_for_test(&mut runtime, &source, &mut prepared).expect("base commit");

    let notice_id = runtime.append_replaceable_semantic_notice(SemanticNotice::new(
        "feedback",
        NoticeTone::Neutral,
        "Preparing feedback report while external work is blocking",
    ));
    for index in 0..6 {
        runtime.append_raw_transcript_entry(format!("later {index:02}\n").as_bytes());
    }
    source = runtime.prepare_transcript_source(None);
    prepared = prepare_test_source_for_current_area(&runtime, &source);
    commit_prepared_for_test(&mut runtime, &source, &mut prepared).expect("held commit");
    let TranscriptCommitState::Stable(held) = &runtime.transcript_commit_state else {
        panic!("stable held projection");
    };
    assert!(held.visual_offset > held.history_visual_offset);

    let quiet = runtime.plan_transcript_scroll(&prepared);
    assert!(quiet.source_compatible);
    assert_eq!(quiet.semantic_rows, 0);
    assert!(quiet.finality_hold);

    assert!(
        runtime
            .replace_semantic_notice(
                notice_id,
                SemanticNotice::new("feedback", NoticeTone::Success, "Feedback report ready",),
            )
            .expect("replace pending notice")
    );
    source = runtime.prepare_transcript_source(None);
    prepared = prepare_test_source_for_current_area(&runtime, &source);
    let replaced = runtime.plan_transcript_scroll(&prepared);
    assert!(!replaced.source_compatible);
    assert_eq!(replaced.semantic_rows, 0);
    assert_eq!(replaced.planned_rows, 0);
    commit_prepared_for_test(&mut runtime, &source, &mut prepared).expect("replacement rebase");

    source = runtime.prepare_transcript_source(None);
    assert!(contains_bytes(&source.bytes, b"report ready"));
    prepared = prepare_test_source_for_current_area(&runtime, &source);
    let settle = runtime.plan_transcript_scroll(&prepared);
    assert!(settle.source_compatible);
    assert!(settle.semantic_rows > 0);
    commit_prepared_for_test(&mut runtime, &source, &mut prepared).expect("replacement settles");
    let TranscriptCommitState::Stable(settled) = runtime.transcript_commit_state else {
        panic!("stable settled projection");
    };
    assert_eq!(settled.visual_offset, settled.history_visual_offset);
}

#[test]
fn preflush_command_output_and_consolidated_output_have_equal_geometry() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(12, 10, 6),
        ..TranscriptRuntime::default()
    };
    runtime
        .write_command_output_chunk(
            Styles::default(),
            Stream::Stdout,
            b"first physical row\nsecond physical row\n",
            true,
        )
        .expect("live command output");
    let live_source = runtime.prepare_transcript_source(None);
    let live = prepare_test_source_for_current_area(&runtime, &live_source);
    let live_rows = live.line_visual_rows.clone();
    let live_total = total_visual_rows_for_test(&live_rows);

    runtime
        .flush_command_output_summary(Styles::default(), true)
        .expect("consolidated command output");
    let consolidated_source = runtime.prepare_transcript_source(None);
    let consolidated = prepare_test_source_for_current_area(&runtime, &consolidated_source);

    assert_eq!(total_visual_rows_for_test(&consolidated.line_visual_rows), live_total);
    assert_eq!(
        (
            consolidated.selection.top_row,
            consolidated.selection.bottom_row,
            consolidated.selection.start_line,
            consolidated.selection.partial_skip_rows,
            consolidated.selection.line_count,
            consolidated.selection.last_visible_row,
        ),
        (
            live.selection.top_row,
            live.selection.bottom_row,
            live.selection.start_line,
            live.selection.partial_skip_rows,
            live.selection.line_count,
            live.selection.last_visible_row,
        )
    );
    assert_eq!(consolidated.cursor, live.cursor);
}

#[test]
fn recorded_write_matrix_keeps_cache_entries_and_cursor_in_lockstep() {
    struct Case {
        bytes: &'static [u8],
        class: RawEntryClass,
    }
    let cases = [
        Case {
            bytes: b"plain recorded\n",
            class: RawEntryClass::UnknownRaw,
        },
        Case {
            bytes: b"tool recorded\n",
            class: RawEntryClass::ToolStatus,
        },
        Case {
            bytes: b"command recorded\n",
            class: RawEntryClass::CommandOutput,
        },
    ];

    for case in cases {
        let mut runtime = TranscriptRuntime::default();
        let entry_id = runtime.write_transcript_classified(case.bytes, true, case.class);
        assert_ne!(entry_id, 0);
        assert_eq!(runtime.raw_entry_class(entry_id), Some(case.class));
        assert_eq!(runtime.store.transcript, case.bytes);
        assert_eq!((runtime.store.cursor_row, runtime.store.cursor_col), (2, 1));

        let before = runtime.store.transcript.clone();
        assert_eq!(
            runtime.write_transcript_classified(b"transient\n", false, case.class),
            0
        );
        assert_eq!(runtime.store.transcript, before);
        assert_eq!(runtime.entries().len(), 1);
        assert_eq!((runtime.store.cursor_row, runtime.store.cursor_col), (3, 1));
    }
}

#[test]
fn cursor_and_cache_writes_preserve_overflow_and_chunk_boundaries() {
    let mut status = TranscriptRuntime::default();
    let status_id = status.append_raw_transcript_entry(b"Running npm test\n");
    status
        .write_command_output_chunk(Styles::default(), Stream::Stdout, b"ok\n", true)
        .expect("command output");
    assert!(status.update_raw_bytes_entry(status_id, b"Ran npm test\n"));
    let status_source = status.prepare_transcript_source(None).bytes;
    assert!(contains_bytes(&status_source, b"Ran npm test"));
    assert!(contains_bytes(&status_source, b"ok"));
    assert!(!contains_bytes(&status_source, b"Running npm test"));

    for (text, expected_rows) in [(b"abcdef".as_slice(), 2_u16), (b"abcdef\nghijkl".as_slice(), 4_u16)] {
        let mut runtime = TranscriptRuntime {
            layout: transcript_test_layout(3, 40, 37),
            ..TranscriptRuntime::default()
        };
        runtime.store.cursor_row = 1;
        runtime.store.cursor_col = 1;
        assert_eq!(visual_rows_for_line(text, runtime.layout.cols()), expected_rows);
        runtime.advance_cursor(text);
        assert_eq!(runtime.store.cursor_row, expected_rows);
    }

    let mut continuation = TranscriptRuntime {
        layout: transcript_test_layout(80, 40, 35),
        has_painted_transcript: true,
        ..TranscriptRuntime::default()
    };
    continuation.store.cursor_row = 35;
    continuation.store.cursor_col = 40;
    continuation.viewport.viewport_top_row = 35;
    continuation.write_transcript_bytes(&vec![b'X'; 1_000], true);
    assert_eq!(continuation.viewport.viewport_top_row, 35);
    assert_eq!(continuation.store.cursor_row, 40);

    let mut replaceable = TranscriptRuntime {
        layout: transcript_test_layout(10, 40, 35),
        ..TranscriptRuntime::default()
    };
    replaceable.store.cursor_row = 35;
    replaceable.store.cursor_col = 1;
    replaceable.viewport.viewport_top_row = 35;
    let mut replaceable_text = Vec::new();
    for line in 0..10 {
        if line > 0 {
            replaceable_text.push(b'\n');
        }
        replaceable_text.extend_from_slice(b"XXXXXXXXXX");
    }
    replaceable.append_replaceable_transcript_line(&replaceable_text);
    assert_eq!(replaceable.viewport.viewport_top_row, 35);
    assert_eq!(replaceable.store.cursor_row, 40);

    let cursor_runtime = || {
        let mut runtime = TranscriptRuntime {
            layout: transcript_test_layout(80, 40, 35),
            ..TranscriptRuntime::default()
        };
        runtime.store.cursor_row = 35;
        runtime.store.cursor_col = 1;
        runtime.viewport.viewport_top_row = 35;
        runtime
    };
    let mut single = cursor_runtime();
    let mut split = cursor_runtime();
    single.write_transcript_bytes(&vec![b'X'; 2_000], true);
    split.write_transcript_bytes(&vec![b'X'; 1_000], true);
    split.write_transcript_bytes(&vec![b'X'; 1_000], true);
    assert_eq!(
        (
            single.viewport.viewport_top_row,
            single.store.cursor_row,
            single.store.cursor_col
        ),
        (
            split.viewport.viewport_top_row,
            split.store.cursor_row,
            split.store.cursor_col
        )
    );
}

#[test]
fn projection_cache_dirtiness_tracks_the_earliest_transcript_position() {
    let mut dirty = ProjectionCacheDirty::Clean;
    dirty.mark_entry(1, 3);
    dirty.mark_entry(9, 1);
    assert_eq!(dirty, ProjectionCacheDirty::Entry { id: 9, index: 1 });
}

#[test]
fn cached_entry_prefix_rejects_retention_and_repositioning() {
    let original = [
        TranscriptEntry::RawBytes {
            id: 1,
            inline_hidden: false,
            created_at_ms: 0,
            bytes: b"one".to_vec(),
            class: RawEntryClass::UnknownRaw,
            lifecycle_pinned: false,
        },
        TranscriptEntry::RawBytes {
            id: 2,
            inline_hidden: false,
            created_at_ms: 0,
            bytes: b"two".to_vec(),
            class: RawEntryClass::UnknownRaw,
            lifecycle_pinned: false,
        },
    ];
    let retained = [
        original[1].clone(),
        TranscriptEntry::RawBytes {
            id: 3,
            inline_hidden: false,
            created_at_ms: 0,
            bytes: b"three".to_vec(),
            class: RawEntryClass::UnknownRaw,
            lifecycle_pinned: false,
        },
    ];
    let repositioned = [original[1].clone(), original[0].clone()];
    let boundary = entry_prefix_boundary_id(&original, original.len());

    assert!(cached_entry_prefix_matches(&original, original.len(), boundary));
    assert!(!cached_entry_prefix_matches(&retained, original.len(), boundary));
    assert!(!cached_entry_prefix_matches(&repositioned, original.len(), boundary));
}

#[test]
fn full_transcript_cache_reuses_hits_and_rebuilds_a_dirty_suffix() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 40, 4),
        transcript_depth: TranscriptDepth::Full,
        ..TranscriptRuntime::default()
    };
    for _ in 0..32 {
        runtime.append_raw_bytes_entry_classified(b"retained\n", RawEntryClass::UnknownRaw);
    }

    let first = runtime
        .cached_full_transcript_projection(None)
        .expect("initial projection builds") as *const Projection;
    let hit = runtime
        .cached_full_transcript_projection(None)
        .expect("unchanged projection is cached") as *const Projection;
    assert_eq!(first, hit);

    let last_entry_id = runtime.entries().last().expect("entry exists").id();
    assert!(runtime.update_raw_bytes_entry(last_entry_id, b"changed tail\n"));
    let updated = runtime
        .cached_full_transcript_projection(None)
        .expect("dirty suffix rebuilds")
        .clone();
    let baseline = runtime
        .build_full_transcript_projection(None)
        .expect("uncached baseline builds");
    assert_eq!(updated, baseline);
}

#[test]
fn cancelled_projection_rebuild_preserves_the_previous_cache_for_retry() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 40, 4),
        transcript_depth: TranscriptDepth::Full,
        ..TranscriptRuntime::default()
    };
    for _ in 0..4_500 {
        runtime.append_raw_bytes_entry_classified(b"retained\n", RawEntryClass::UnknownRaw);
    }
    let previous = runtime
        .cached_full_transcript_projection(None)
        .expect("initial projection builds")
        .clone();
    let first_entry_id = runtime.entries()[0].id();
    assert!(runtime.update_raw_bytes_entry(first_entry_id, b"changed\n"));

    let mut checkpoint = BuildCheckpoint::init(|| true);
    assert!(
        runtime
            .cached_full_transcript_projection_interruptible(None, Some(&mut checkpoint))
            .is_err()
    );
    assert_eq!(
        runtime.full_transcript_projection_cache.full.entries[0]
            .as_ref()
            .expect("previous cache remains")
            .projection,
        previous
    );

    let retry = runtime
        .cached_full_transcript_projection(None)
        .expect("retry completes")
        .clone();
    let baseline = runtime
        .build_full_transcript_projection(None)
        .expect("uncached baseline builds");
    assert_eq!(retry, baseline);
}

#[test]
fn recorded_command_output_wrappers_rebuild_and_seal_one_atomic_projection() {
    let mut runtime = TranscriptRuntime::default();
    let lifecycle = lifecycle_id(91, "atomic-command");

    let entry_id = runtime
        .write_recorded_command_output_chunk_atomic(
            Styles::default(),
            Some(&lifecycle),
            Stream::Stdout,
            b"atomic output\n",
        )
        .expect("recorded chunk")
        .expect("entry identity");

    assert_eq!(runtime.open_command_output_lifecycle_id(), Some(&lifecycle));
    assert!(
        runtime
            .store
            .transcript
            .windows(b"atomic output".len())
            .any(|bytes| bytes == b"atomic output")
    );
    assert_eq!(runtime.raw_entry_class(entry_id), Some(RawEntryClass::CommandOutput));

    runtime
        .flush_recorded_command_output_summary_atomic(Styles::default(), Some(&lifecycle))
        .expect("recorded summary");

    assert!(runtime.open_command_output_lifecycle_id().is_none());
    assert_eq!(runtime.store.command.command_output_blocks[0].entry_id, Some(entry_id));
}

#[test]
fn frame_sink_and_notification_bell_share_recording_and_metrics() {
    let output = CapturingTerminalOutput::new();
    let mut recorded = Vec::new();
    let mut metrics = Metrics::default();

    {
        let mut recorder = |bytes: &[u8]| {
            recorded.extend_from_slice(bytes);
        };
        let mut sink = TranscriptRuntime::frame_sink(&output, &mut recorder);
        assert_eq!(sink.write_frame(&mut metrics, b"frame"), FrameSinkWriteResult::Complete);
    }
    assert_eq!(
        TranscriptRuntime::write_notification_bell(
            &output,
            &mut |bytes: &[u8]| recorded.extend_from_slice(bytes),
            &mut metrics,
        ),
        FrameSinkWriteResult::Complete
    );

    assert_eq!(output.written(), b"frame\x07");
    assert_eq!(recorded, b"frame\x07");
    assert_eq!(metrics.ansi_bytes(), 6);
}

#[test]
fn frame_sink_writer_reports_and_records_only_an_accepted_prefix() {
    struct PartialOutput;

    impl TerminalOutput for PartialOutput {
        fn write_frame(&self, _bytes: &[u8]) -> Result<(), TerminalFrameWriteError> {
            Err(TerminalFrameWriteError::new(
                2,
                TerminalOutputError::Failed("closed".to_owned()),
            ))
        }
    }

    let mut recorded = Vec::new();
    let mut metrics = Metrics::default();
    let result = TranscriptRuntime::write_frame_sink(
        &PartialOutput,
        &mut |bytes: &[u8]| recorded.extend_from_slice(bytes),
        &mut metrics,
        b"frame",
    );

    assert_eq!(
        result,
        FrameSinkWriteResult::Partial {
            accepted_bytes: 2,
            error: "this process's own terminal could not be written to: closed".to_owned(),
        }
    );
    assert_eq!(recorded, b"fr");
    assert_eq!(metrics.ansi_bytes(), 2);
}

fn apply_completed_read_for_finality_test(
    runtime: &mut TranscriptRuntime,
    turn: u64,
    call: &str,
    group: Option<ToolPresentationGroupId>,
) {
    let id = lifecycle_id(turn, call);
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
            id: id.clone(),
            presentation_group: group,
            reconciles: None,
            tool_name: ToolName::new("read_file").expect("valid tool name"),
            activity_kind: ToolActivityKind::Read,
            arguments_json: None,
            place_after_current_transcript: false,
            resolved_display_target: None,
        }))
        .expect("tool starts");
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::Terminal(FinishedTool {
            id,
            outcome: ToolOutcome::new(ToolOutcomeKind::Completed, "Read finality fixture"),
            result: None,
            result_memory: None,
            command_artifact_handle: None,
        }))
        .expect("tool finishes");
}

#[test]
fn finality_candidates_keep_replaceable_grouped_mixed_and_global_floors_distinct() {
    let mut independent = TranscriptRuntime {
        layout: transcript_test_layout(60, 12, 8),
        ..TranscriptRuntime::default()
    };
    apply_completed_read_for_finality_test(
        &mut independent,
        5,
        "boundary",
        Some(ToolPresentationGroupId::new(TurnId::new(5), StepId::new(1))),
    );
    independent
        .finish_lifecycle_batch()
        .expect("terminal batch remains unfenced");
    independent.append_raw_transcript_entry(b"settled context line\n");
    independent.append_replaceable_transcript_line_silent(b"working status line");
    let source = independent.prepare_transcript_source(None);
    assert_eq!(source.finality.tool_turn_floors.len(), 1);
    assert!(source.replaceable_last_line);
    assert!(
        source.replaceable_start > source.finality.tool_turn_floors[0].start_byte,
        "replaceable-tail geometry must not overwrite the tool-turn floor"
    );

    let mut grouped = TranscriptRuntime {
        layout: transcript_test_layout(80, 14, 10),
        ..TranscriptRuntime::default()
    };
    grouped.store.presentation_mode = PresentationMode::Minimal;
    let first_group = ToolPresentationGroupId::new(TurnId::new(9), StepId::new(1));
    for call in ["group-a-1", "group-a-2", "group-a-3"] {
        apply_completed_read_for_finality_test(&mut grouped, 9, call, Some(first_group));
    }
    grouped.append_raw_transcript_entry(b"SECOND_GROUP_INTRO\n");
    let newest_group = ToolPresentationGroupId::new(TurnId::new(9), StepId::new(2));
    apply_completed_read_for_finality_test(&mut grouped, 9, "group-b-1", Some(newest_group));
    let grouped_source = grouped.prepare_transcript_source(None);
    assert_eq!(grouped_source.finality.tool_turn_floors.len(), 1);
    let intro = grouped_source
        .bytes
        .windows(b"SECOND_GROUP_INTRO".len())
        .position(|window| window == b"SECOND_GROUP_INTRO")
        .expect("group separator renders");
    assert_eq!(grouped_source.finality.tool_turn_floors[0].turn, TurnId::new(9));
    assert!(grouped_source.finality.tool_turn_floors[0].start_byte > intro);

    let mut mixed = TranscriptRuntime {
        layout: transcript_test_layout(80, 14, 10),
        ..TranscriptRuntime::default()
    };
    mixed.store.presentation_mode = PresentationMode::Minimal;
    apply_completed_read_for_finality_test(
        &mut mixed,
        10,
        "mixed-group-a",
        Some(ToolPresentationGroupId::new(TurnId::new(10), StepId::new(1))),
    );
    apply_completed_read_for_finality_test(&mut mixed, 10, "mixed-legacy", None);
    mixed.append_raw_transcript_entry(b"LATEST_GROUP_INTRO\n");
    apply_completed_read_for_finality_test(
        &mut mixed,
        10,
        "mixed-group-b",
        Some(ToolPresentationGroupId::new(TurnId::new(10), StepId::new(2))),
    );
    let mixed_source = mixed.prepare_transcript_source(None);
    let latest_intro = mixed_source
        .bytes
        .windows(b"LATEST_GROUP_INTRO".len())
        .position(|window| window == b"LATEST_GROUP_INTRO")
        .expect("latest group separator renders");
    assert_eq!(mixed_source.finality.tool_turn_floors.len(), 1);
    assert!(mixed_source.finality.tool_turn_floors[0].start_byte < latest_intro);

    let mut unidentified = TranscriptRuntime::default();
    unidentified
        .store
        .append_pinned_tool_status_atomic(b"running unidentified tool\n");
    let unidentified_source = unidentified.prepare_transcript_source(None);
    assert!(unidentified_source.finality.tool_turn_floors.is_empty());
    assert!(unidentified_source.finality.mutation_pin_start.is_some());
}

#[test]
fn structured_retention_matrix_preserves_newest_content_and_owner_geometry() {
    let mut raw = TranscriptRuntime::default();
    raw.store.max_retained_transcript_bytes = 32;
    for line in [b"raw-one-12345\n", b"raw-two-12345\n", b"raw-three-123\n"] {
        raw.write_transcript(line, true);
    }
    assert!(raw.store.retained_structured_bytes() <= 32);
    assert!(!contains_bytes(&raw.store.transcript, b"raw-one"));
    assert!(contains_bytes(&raw.store.transcript, b"raw-three"));

    let mut ordered = TranscriptRuntime::default();
    for index in 0..512 {
        ordered.append_raw_bytes_entry(format!("retained-entry-{index:04}\n").as_bytes());
    }
    ordered.store.max_retained_transcript_bytes = 1_024;
    ordered.enforce_structured_retention(None);
    assert!(ordered.store.retained_structured_bytes() <= 1_024);
    assert!(ordered.entries().windows(2).all(|pair| pair[0].id() < pair[1].id()));
    assert!(!contains_bytes(&ordered.store.transcript, b"retained-entry-0000"));
    assert!(contains_bytes(&ordered.store.transcript, b"retained-entry-0511"));

    let mut assistant = TranscriptRuntime::default();
    assistant.store.max_retained_transcript_bytes = 32;
    for chunk in [b"aaaaaaaaaaaaaaaa\n", b"bbbbbbbbbbbbbbbb\n", b"cccccccccccccccc\n"] {
        assistant.stream_assistant_chunk(chunk);
    }
    let tail = assistant.tail_assistant_segments().expect("assistant tail");
    assert!(tail.text.len() <= 32);
    assert!(!contains_bytes(&tail.text, b"aaaaaaaa"));
    assert!(contains_bytes(&tail.text, b"cccccccc"));

    let mut command = TranscriptRuntime::default();
    for index in 0..6 {
        command
            .write_command_output_chunk(
                Styles::default(),
                if index % 2 == 0 { Stream::Stdout } else { Stream::Stderr },
                format!("line-{index:02}\n").as_bytes(),
                true,
            )
            .expect("command line");
    }
    command.store.max_retained_transcript_bytes = 64;
    command.store.command.max_retained_transcript_bytes = 64;
    command
        .write_command_output_chunk(Styles::default(), Stream::Stdout, b"line-06\nline-07\n", true)
        .expect("overflow becomes count-only");
    let block = &command.store.command.command_output_blocks[0];
    assert_eq!(block.total_lines, 8);
    assert!(block.lines.len() < block.total_lines);

    command.clear_transcript();
    assert!(command.entries().is_empty());
    assert!(command.store.command.command_output_blocks.is_empty());
    assert!(command.store.command.folded_command_blocks.is_empty());
}

#[test]
fn lifecycle_anchor_policy_preserves_safe_rewrites_and_falls_back_for_blockers() {
    fn runtime_with_anchor() -> TranscriptRuntime {
        let mut runtime = TranscriptRuntime {
            layout: transcript_test_layout(40, 8, 4),
            ..TranscriptRuntime::default()
        };
        runtime.append_raw_transcript_entry_classified(
            b"pre 0\npre 1\npre 2\npre 3\npre 4\npre 5\n",
            RawEntryClass::SubagentStatus,
        );
        runtime
            .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
                id: lifecycle_id(1, "unfinished"),
                presentation_group: Some(ToolPresentationGroupId::new(TurnId::new(1), StepId::new(1))),
                reconciles: None,
                tool_name: ToolName::new("read_file").expect("valid tool name"),
                activity_kind: ToolActivityKind::Read,
                arguments_json: None,
                place_after_current_transcript: false,
                resolved_display_target: None,
            }))
            .expect("unfinished tool starts");
        let flow = runtime.prepare_transcript_source(None).bytes;
        install_stable_anchor_for_test(&mut runtime, &flow, test_selection(0), 0, 4, 1, 1);
        runtime
    }

    let mut preserved = runtime_with_anchor();
    preserved
        .apply_tool_lifecycle_preserving_normal_buffer_anchor(ToolLifecycleEvent::TurnFinished(TurnFinished {
            turn: TurnId::new(1),
            outcome: TurnPresentationOutcome::Interrupted,
        }))
        .expect("fallback rewrite");
    assert_eq!(
        preserved.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Stable
    );

    let mut retention_blocked = runtime_with_anchor();
    retention_blocked.store.max_retained_transcript_bytes = 0;
    retention_blocked
        .apply_tool_lifecycle_preserving_normal_buffer_anchor(ToolLifecycleEvent::TurnFinished(TurnFinished {
            turn: TurnId::new(1),
            outcome: TurnPresentationOutcome::Interrupted,
        }))
        .expect("retention fallback rewrite");
    assert_eq!(
        retention_blocked.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Invalid
    );

    let mut strict = runtime_with_anchor();
    strict
        .apply_tool_lifecycle(ToolLifecycleEvent::TurnFinished(TurnFinished {
            turn: TurnId::new(1),
            outcome: TurnPresentationOutcome::Interrupted,
        }))
        .expect("strict fallback rewrite");
    assert_eq!(
        strict.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Invalid
    );

    let mut geometry_blocked = runtime_with_anchor();
    geometry_blocked.layout = transcript_test_layout(39, 8, 4);
    geometry_blocked
        .apply_tool_lifecycle_preserving_normal_buffer_anchor(ToolLifecycleEvent::TurnFinished(TurnFinished {
            turn: TurnId::new(1),
            outcome: TurnPresentationOutcome::Interrupted,
        }))
        .expect("geometry fallback rewrite");
    assert_eq!(
        geometry_blocked.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Invalid
    );
}

#[test]
fn lifecycle_status_admission_and_replacement_obey_anchor_retention_boundaries() {
    fn runtime_with_authoritative_anchor(
        max_transcript_bytes: usize,
    ) -> (TranscriptRuntime, TranscriptCommitDiagnostic) {
        let mut runtime = TranscriptRuntime {
            layout: transcript_test_layout(40, 8, 4),
            store: TranscriptStore::new(max_transcript_bytes, usize::MAX),
            ..TranscriptRuntime::default()
        };
        runtime.append_raw_transcript_entry_classified(
            b"pre 0\npre 1\npre 2\npre 3\npre 4\npre 5\n",
            RawEntryClass::SubagentStatus,
        );
        let flow = runtime.prepare_transcript_source(None).bytes;
        install_stable_anchor_for_test(&mut runtime, &flow, test_selection(0), 0, 4, 1, 1);
        let diagnostic = runtime.transcript_commit_diagnostic();
        (runtime, diagnostic)
    }

    let (mut admitted, committed) = runtime_with_authoritative_anchor(16);
    assert!(admitted.prepare_transcript_source(None).recorded_entries_authoritative);
    let id = lifecycle_id(2, "admitted");
    admitted
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
            id: id.clone(),
            presentation_group: None,
            reconciles: None,
            tool_name: ToolName::new("read_file").expect("tool name"),
            activity_kind: ToolActivityKind::Read,
            arguments_json: None,
            place_after_current_transcript: false,
            resolved_display_target: None,
        }))
        .expect("status admission");
    assert_eq!(admitted.transcript_commit_diagnostic(), committed);
    let admitted_entry = admitted.tool_activity_record(&id).expect("admitted status").entry.get();
    let admitted_label = admitted
        .tool_status_entry_label(admitted_entry)
        .expect("admitted label")
        .to_vec();
    assert!(contains_bytes(
        &admitted.prepare_transcript_source(None).bytes,
        &admitted_label
    ));

    admitted
        .apply_tool_lifecycle(ToolLifecycleEvent::Terminal(FinishedTool {
            id,
            outcome: ToolOutcome::new(ToolOutcomeKind::Completed, "Read complete"),
            result: None,
            result_memory: None,
            command_artifact_handle: None,
        }))
        .expect("terminal status replacement");
    assert_eq!(admitted.transcript_commit_diagnostic(), committed);
    let completed_label = admitted
        .tool_status_entry_label(admitted_entry)
        .expect("completed label")
        .to_vec();
    assert!(contains_bytes(
        &admitted.prepare_transcript_source(None).bytes,
        &completed_label
    ));

    let (mut pruned, _) = runtime_with_authoritative_anchor(usize::MAX);
    pruned.store.max_retained_transcript_bytes = 1;
    let pruned_id = lifecycle_id(3, "pruned");
    pruned
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
            id: pruned_id,
            presentation_group: None,
            reconciles: None,
            tool_name: ToolName::new("read_file").expect("tool name"),
            activity_kind: ToolActivityKind::Read,
            arguments_json: None,
            place_after_current_transcript: false,
            resolved_display_target: None,
        }))
        .expect("retention-capped status admission");
    assert_eq!(
        pruned.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Invalid
    );
    let pruned_source = pruned.prepare_transcript_source(None).bytes;
    assert!(!contains_bytes(&pruned_source, b"pre 0"));
    assert_eq!(pruned.lifecycle_pin_count(), 1);

    let (mut geometry, _) = runtime_with_authoritative_anchor(usize::MAX);
    let geometry_id = lifecycle_id(4, "geometry");
    geometry
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
            id: geometry_id.clone(),
            presentation_group: None,
            reconciles: None,
            tool_name: ToolName::new("read_file").expect("tool name"),
            activity_kind: ToolActivityKind::Read,
            arguments_json: None,
            place_after_current_transcript: false,
            resolved_display_target: None,
        }))
        .expect("status admission before geometry change");
    let geometry_flow = geometry.prepare_transcript_source(None).bytes;
    install_stable_anchor_for_test(&mut geometry, &geometry_flow, test_selection(0), 0, 4, 1, 2);
    geometry.layout = transcript_test_layout(20, 8, 4);
    geometry
        .apply_tool_lifecycle_preserving_normal_buffer_anchor(ToolLifecycleEvent::Progress {
            id: geometry_id,
            text: "Reading updated".to_owned(),
        })
        .expect("status replacement after geometry change");
    assert_eq!(
        geometry.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Invalid
    );

    let mut retention_rewrite = TranscriptRuntime {
        layout: transcript_test_layout(40, 8, 4),
        ..TranscriptRuntime::default()
    };
    retention_rewrite
        .append_raw_transcript_entry_classified(b"ordinary retained entry\n", RawEntryClass::SubagentStatus);
    let retention_id = lifecycle_id(5, "retention-rewrite");
    retention_rewrite
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(started_tool(
            retention_id.clone(),
            "read_file",
            ToolActivityKind::Read,
        )))
        .expect("status before retention rewrite");
    retention_rewrite.store.max_retained_transcript_bytes = retention_rewrite.store.retained_structured_bytes();
    let retention_flow = retention_rewrite.prepare_transcript_source(None).bytes;
    install_stable_anchor_for_test(&mut retention_rewrite, &retention_flow, test_selection(0), 0, 4, 1, 3);
    retention_rewrite
        .apply_tool_lifecycle_preserving_normal_buffer_anchor(ToolLifecycleEvent::Progress {
            id: retention_id,
            text: "replacement that requires structured retention".to_owned(),
        })
        .expect("retention-changing status replacement");
    assert_eq!(
        retention_rewrite.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Invalid
    );

    let mut cache_capped = TranscriptRuntime {
        layout: transcript_test_layout(40, 8, 4),
        ..TranscriptRuntime::default()
    };
    let cache_id = lifecycle_id(6, "cache-capped");
    cache_capped
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(started_tool(
            cache_id.clone(),
            "read_file",
            ToolActivityKind::Read,
        )))
        .expect("status before cache-capped rewrite");
    cache_capped.store.max_transcript_bytes = cache_capped.store.transcript.len();
    let cache_flow = cache_capped.prepare_transcript_source(None).bytes;
    install_stable_anchor_for_test(&mut cache_capped, &cache_flow, test_selection(0), 0, 4, 1, 4);
    let cache_commit = cache_capped.transcript_commit_diagnostic();
    cache_capped
        .apply_tool_lifecycle_preserving_normal_buffer_anchor(ToolLifecycleEvent::Progress {
            id: cache_id,
            text: "replacement that crosses the visible cache cap".to_owned(),
        })
        .expect("cache-capped status replacement");
    assert_eq!(cache_capped.transcript_commit_diagnostic(), cache_commit);
}

#[test]
fn lifecycle_batch_and_command_terminal_rewrites_preserve_canonical_anchors() {
    let mut batch = TranscriptRuntime {
        layout: transcript_test_layout(48, 12, 8),
        store: TranscriptStore::new(64, usize::MAX),
        ..TranscriptRuntime::default()
    };
    batch.append_raw_transcript_entry_classified(make_long_paste_prompt(40).as_bytes(), RawEntryClass::SubagentStatus);
    for call in ["first", "second"] {
        batch
            .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(started_tool(
                lifecycle_id(1, call),
                "read_file",
                ToolActivityKind::Read,
            )))
            .expect("batch status starts");
    }
    let batch_flow = batch.prepare_transcript_source(None);
    assert!(batch_flow.recorded_entries_authoritative);
    let batch_prepared = batch.prepare_transcript_surface_paint_for_area(FrameRect {
        top: batch.viewport.owned_top_row,
        bottom: batch.layout.content_bottom(),
    });
    install_stable_anchor_for_test(
        &mut batch,
        &batch_flow.bytes,
        batch_prepared.selection,
        0,
        batch_prepared.cursor.row,
        batch_prepared.cursor.col,
        5,
    );
    let batch_commit = batch.transcript_commit_diagnostic();
    batch
        .apply_tool_lifecycle_preserving_normal_buffer_anchor(ToolLifecycleEvent::TurnFinished(TurnFinished {
            turn: TurnId::new(1),
            outcome: TurnPresentationOutcome::Interrupted,
        }))
        .expect("batch fallback rewrite");
    assert_eq!(batch.transcript_commit_diagnostic(), batch_commit);

    let mut command = TranscriptRuntime {
        layout: transcript_test_layout(40, 8, 4),
        ..TranscriptRuntime::default()
    };
    command.append_raw_transcript_entry_classified(
        b"pre 0\npre 1\npre 2\npre 3\npre 4\npre 5\n",
        RawEntryClass::SubagentStatus,
    );
    let command_id = lifecycle_id(2, "cancelled-command");
    let mut command_start = started_tool(command_id.clone(), "run_command", ToolActivityKind::Command);
    command_start.arguments_json = Some(r#"{"command":"sleep 30"}"#.to_owned());
    command
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(command_start))
        .expect("command starts");
    command
        .write_command_output_chunk_for_lifecycle(
            Styles::default(),
            Some(&command_id),
            Stream::Stdout,
            b"waiting\n",
            true,
        )
        .expect("command output");
    let command_flow = command.prepare_transcript_source(None).bytes;
    install_stable_anchor_for_test(&mut command, &command_flow, test_selection(0), 0, 4, 1, 6);
    command
        .apply_tool_lifecycle(ToolLifecycleEvent::Terminal(FinishedTool {
            id: command_id.clone(),
            outcome: ToolOutcome::new(ToolOutcomeKind::Cancelled, "Command cancelled"),
            result: None,
            result_memory: Some(ToolResultMemory::inline(0, 0, false)),
            command_artifact_handle: None,
        }))
        .expect("command terminal replacement");
    assert_eq!(
        command.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Stable
    );
    let command_record = command.tool_activity_record(&command_id).expect("command record");
    let detail = command
        .store
        .command
        .tool_details
        .iter()
        .find(|detail| detail.entry_id == command_record.entry.get())
        .expect("command detail");
    assert!(detail.command_output_entry_id.is_some());
    assert!(contains_bytes(
        command
            .tool_status_entry_label(command_record.entry.get())
            .expect("command terminal label"),
        b"Command cancelled"
    ));
}

#[test]
fn lifecycle_pin_cleanup_matrix_defers_pruning_until_the_turn_fence() {
    let mut runtime = TranscriptRuntime::default();
    runtime.store.max_retained_transcript_bytes = 48;
    for call in ["first", "second"] {
        apply_completed_read_for_finality_test(&mut runtime, 1, call, None);
    }
    runtime.append_raw_transcript_entry(b"ordinary output that creates retention pressure\n");
    let pinned = runtime
        .entries()
        .iter()
        .filter(|entry| runtime.is_lifecycle_pinned(entry.id()))
        .map(TranscriptEntry::id)
        .collect::<Vec<_>>();
    assert_eq!(pinned.len(), 2);
    assert!(
        pinned
            .iter()
            .all(|id| runtime.entries().iter().any(|entry| entry.id() == *id))
    );

    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::TurnFinished(TurnFinished {
            turn: TurnId::new(1),
            outcome: TurnPresentationOutcome::Completed,
        }))
        .expect("turn fence");
    assert_eq!(runtime.lifecycle_pin_count(), 2);
    runtime.finish_lifecycle_batch().expect("batch cleanup");
    runtime.append_raw_transcript_entry(b"next ordinary retention pass\n");

    assert_eq!(runtime.lifecycle_pin_count(), 0);
    assert_eq!(runtime.tool_activity_record_count(), 0);
    assert!(
        pinned
            .iter()
            .any(|id| !runtime.entries().iter().any(|entry| entry.id() == *id))
    );
}

#[test]
fn lifecycle_reposition_and_pin_cleanup_reconcile_canonical_anchor_retention() {
    enum Mutation {
        Reposition,
        Cleanup,
    }
    struct Case {
        mutation: Mutation,
        retention_prunes_anchor: bool,
    }

    for case in [
        Case {
            mutation: Mutation::Reposition,
            retention_prunes_anchor: false,
        },
        Case {
            mutation: Mutation::Reposition,
            retention_prunes_anchor: true,
        },
        Case {
            mutation: Mutation::Cleanup,
            retention_prunes_anchor: false,
        },
        Case {
            mutation: Mutation::Cleanup,
            retention_prunes_anchor: true,
        },
    ] {
        let mut runtime = TranscriptRuntime {
            layout: transcript_test_layout(48, 12, 8),
            store: TranscriptStore::new(64, usize::MAX),
            ..TranscriptRuntime::default()
        };
        let long_paste = make_long_paste_prompt(40);
        let anchored = if case.retention_prunes_anchor {
            b"anchored lifecycle transcript\n".as_slice()
        } else {
            long_paste.as_bytes()
        };
        runtime.append_raw_transcript_entry_classified(anchored, RawEntryClass::SubagentStatus);
        let id = lifecycle_id(
            94,
            match case.mutation {
                Mutation::Reposition => "reposition-command",
                Mutation::Cleanup => "cleanup-command",
            },
        );
        runtime
            .apply_tool_lifecycle(ToolLifecycleEvent::Provisional(ProvisionalTool {
                id: id.clone(),
                presentation_group: None,
                tool_name: Some(ToolName::new("run_command").expect("tool name")),
                activity_kind: ToolActivityKind::Command,
            }))
            .expect("provisional lifecycle");

        match case.mutation {
            Mutation::Reposition => {
                runtime.append_semantic_notice(SemanticNotice {
                    topic: "permissions".to_owned(),
                    tone: NoticeTone::Success,
                    body: "Auto agent approved this request: Running command.".to_owned(),
                    visibility: NoticeVisibility::FullOnly,
                });
            }
            Mutation::Cleanup => {
                runtime
                    .apply_tool_lifecycle(ToolLifecycleEvent::TurnFinished(TurnFinished {
                        turn: id.turn,
                        outcome: TurnPresentationOutcome::Completed,
                    }))
                    .expect("turn finished");
                runtime
                    .apply_tool_lifecycle(ToolLifecycleEvent::Terminal(FinishedTool {
                        id: id.clone(),
                        outcome: ToolOutcome::new(ToolOutcomeKind::Completed, "Cleanup complete"),
                        result: None,
                        result_memory: None,
                        command_artifact_handle: None,
                    }))
                    .expect("late terminal");
            }
        }

        let source = runtime.prepare_transcript_source(None);
        assert!(source.recorded_entries_authoritative);
        let prepared = runtime.prepare_transcript_surface_paint_for_area(FrameRect {
            top: runtime.viewport.owned_top_row,
            bottom: runtime.layout.content_bottom(),
        });
        install_stable_anchor_for_test(
            &mut runtime,
            &source.bytes,
            prepared.selection,
            prepared.source_visual_offset(),
            prepared.cursor.row,
            prepared.cursor.col,
            94,
        );
        let committed = runtime.transcript_commit_diagnostic();
        if case.retention_prunes_anchor {
            runtime.store.max_retained_transcript_bytes = runtime.store.retained_structured_bytes() - anchored.len();
        }

        match case.mutation {
            Mutation::Reposition => {
                let mut started = started_tool(id, "run_command", ToolActivityKind::Command);
                started.arguments_json = Some(r#"{"command":"seq 1 1"}"#.to_owned());
                started.place_after_current_transcript = true;
                runtime
                    .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(started))
                    .expect("authoritative reposition");
            }
            Mutation::Cleanup => runtime.finish_lifecycle_batch().expect("lifecycle pin cleanup"),
        }

        if case.retention_prunes_anchor {
            assert_eq!(
                runtime.transcript_commit_diagnostic().state,
                TranscriptCommitDiagnosticState::Invalid,
                "{} retention-prune case must invalidate",
                match case.mutation {
                    Mutation::Reposition => "reposition",
                    Mutation::Cleanup => "cleanup",
                }
            );
            assert!(!contains_bytes(
                &runtime.prepare_transcript_source(None).bytes,
                anchored
            ));
        } else {
            assert_eq!(runtime.transcript_commit_diagnostic(), committed);
            assert!(contains_bytes(&runtime.prepare_transcript_source(None).bytes, anchored));
        }
        if matches!(case.mutation, Mutation::Cleanup) {
            assert_eq!(runtime.lifecycle_pin_count(), 0);
            assert_eq!(runtime.tool_activity_record_count(), 0);
        }
    }
}

#[test]
fn invalid_origin_rebases_through_partial_retries_before_restoring_append() {
    let flow = b"0\n1\n2\n3\n4\n5\n6\n7";
    let grown_flow = b"0\n1\n2\n3\n4\n5\n6\n7\n8\n9";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };

    for attempt in 0..2 {
        let source = test_source(flow, runtime.layout.cols());
        let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
        assert_eq!(prepared.selection.start_line, 4);
        let facts = runtime.plan_transcript_scroll(&prepared);
        assert!(facts.recovery_rebase);
        assert!(!facts.recovery_projection_deferred);
        assert_eq!(facts.planned_rows, 0);

        let transition = commit_prepared_accepting_for_test(
            &mut runtime,
            &source,
            &mut prepared,
            0,
            crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
        )
        .expect("partial invalid-origin rebase");
        assert!(transition.recovery_rebase);
        assert!(transition.document_append.is_empty());

        let recovery = runtime.transcript_commit_diagnostic();
        assert_eq!(
            recovery.state,
            TranscriptCommitDiagnosticState::Recovering,
            "partial retry {attempt}"
        );
        assert_eq!(recovery.remaining_inline_rows, 0);
        assert!(runtime.stable_transcript_projection_for_flow(flow).is_none());
    }

    let source = test_source(flow, runtime.layout.cols());
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    let facts = runtime.plan_transcript_scroll(&prepared);
    assert!(facts.recovery_rebase);
    assert!(!facts.recovery_projection_deferred);
    let transition = commit_prepared_accepting_for_test(
        &mut runtime,
        &source,
        &mut prepared,
        facts.planned_rows,
        crate::terminal_diff::ShadowCommitState::Committed,
    )
    .expect("complete invalid-origin rebase");
    assert!(transition.document_append.is_empty());

    let settled = runtime.transcript_commit_diagnostic();
    assert_eq!(settled.state, TranscriptCommitDiagnosticState::Stable);
    assert_eq!(settled.remaining_inline_rows, 0);
    let stable = runtime
        .stable_transcript_projection_for_flow(flow)
        .expect("complete repaint establishes the source origin");
    assert_eq!(stable.selection.start_line, 4);
    assert_eq!(stable.visual_offset, 4);
    let stable_cursor = match &runtime.transcript_commit_state {
        TranscriptCommitState::Stable(anchor) => (anchor.cursor_row, anchor.cursor_col),
        TranscriptCommitState::Invalid | TranscriptCommitState::Recovering(_) => {
            panic!("complete repaint establishes one stable anchor")
        }
    };

    let append_source = test_source(grown_flow, runtime.layout.cols());
    let mut append_prepared = prepare_test_source_for_current_area(&runtime, &append_source);
    let append_facts = runtime.plan_transcript_scroll(&append_prepared);
    assert!(append_facts.source_compatible);
    assert_eq!(append_facts.semantic_rows, 2);
    assert_eq!(append_facts.planned_rows, 2);
    let append_transition = commit_prepared_accepting_for_test(
        &mut runtime,
        &append_source,
        &mut append_prepared,
        append_facts.planned_rows,
        crate::terminal_diff::ShadowCommitState::Committed,
    )
    .expect("append after invalid-origin recovery");
    assert_eq!(append_transition.document_append.bytes, b"\r\n8\r\n9");
    assert_eq!(
        (
            append_transition.document_append.start_row,
            append_transition.document_append.start_col
        ),
        stable_cursor
    );
}

#[test]
fn partial_recovery_driver_covers_projection_cursor_and_replaceable_geometry() {
    struct Case {
        flow: &'static [u8],
        cols: u16,
        initial_bottom: u16,
        attempt_bottom: u16,
        content_bottom: u16,
        accepted_rows: u16,
        replaceable_start: Option<usize>,
        expected_offset: u32,
        expected_cursor: (u16, u16),
        expected_blank_tail: bool,
        expected_replaceable_row: Option<u16>,
    }
    let cases = [
        Case {
            flow: b"abcdefghijklmno\nalpha\n\n",
            cols: 5,
            initial_bottom: 6,
            attempt_bottom: 3,
            content_bottom: 6,
            accepted_rows: 1,
            replaceable_start: None,
            expected_offset: 2,
            expected_cursor: (4, 1),
            expected_blank_tail: true,
            expected_replaceable_row: None,
        },
        Case {
            flow: b"a\nb\nc\n",
            cols: 20,
            initial_bottom: 4,
            attempt_bottom: 2,
            content_bottom: 3,
            accepted_rows: 0,
            replaceable_start: None,
            expected_offset: 1,
            expected_cursor: (3, 1),
            expected_blank_tail: false,
            expected_replaceable_row: None,
        },
        Case {
            flow: b"a\nb\nc\nreplace",
            cols: 20,
            initial_bottom: 5,
            attempt_bottom: 2,
            content_bottom: 6,
            accepted_rows: 1,
            replaceable_start: Some(6),
            expected_offset: 2,
            expected_cursor: (2, 8),
            expected_blank_tail: false,
            expected_replaceable_row: Some(2),
        },
    ];

    for case in cases {
        let mut runtime = TranscriptRuntime {
            layout: transcript_test_layout(case.cols, 10, case.initial_bottom),
            ..TranscriptRuntime::default()
        };
        let stable_source = if let Some(start) = case.replaceable_start {
            test_source_with_replaceable_tail(case.flow, case.cols, start)
        } else {
            test_source(case.flow, case.cols)
        };
        let stable = prepare_test_source_for_current_area(&runtime, &stable_source);
        assert_eq!(stable.selection.start_line, 0);
        install_stable_anchor_for_test(
            &mut runtime,
            case.flow,
            stable.selection,
            0,
            stable.cursor.row,
            stable.cursor.col,
            91,
        );

        runtime.layout = transcript_test_layout(case.cols, 10, case.attempt_bottom);
        let attempt_source = if let Some(start) = case.replaceable_start {
            test_source_with_replaceable_tail(case.flow, case.cols, start)
        } else {
            test_source(case.flow, case.cols)
        };
        let mut attempt = prepare_test_source_for_current_area(&runtime, &attempt_source);
        assert!(runtime.plan_transcript_scroll(&attempt).semantic_rows > u32::from(case.accepted_rows));
        commit_prepared_accepting_for_test(
            &mut runtime,
            &attempt_source,
            &mut attempt,
            case.accepted_rows,
            crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
        )
        .expect("enter production recovery");
        assert!(matches!(
            runtime.transcript_commit_state,
            TranscriptCommitState::Recovering(_)
        ));

        runtime.layout = transcript_test_layout(case.cols, 10, case.content_bottom);
        let source = if let Some(start) = case.replaceable_start {
            test_source_with_replaceable_tail(case.flow, case.cols, start)
        } else {
            test_source(case.flow, case.cols)
        };
        let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
        let facts = runtime.plan_transcript_scroll(&prepared);
        assert!(facts.source_compatible);
        let transition = commit_prepared_accepting_for_test(
            &mut runtime,
            &source,
            &mut prepared,
            facts.planned_rows,
            crate::terminal_diff::ShadowCommitState::Committed,
        )
        .expect("production-painted recovery");
        assert_eq!(transition.visual_offset, case.expected_offset);
        assert_eq!((transition.cursor_row, transition.cursor_col), case.expected_cursor);
        assert_eq!(transition.selection.last_visible_row_blank, case.expected_blank_tail);
        if let Some(row) = case.expected_replaceable_row {
            assert_eq!(transition.selection.replaceable_start_row, row);
            assert_eq!(transition.replaceable_row, row);
        }
    }
}

#[test]
fn wrapped_recovery_defers_at_one_row_then_converges_when_the_area_grows() {
    let flow = b"abcdefghijklmno\nalpha\n\n";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(5, 10, 6),
        ..TranscriptRuntime::default()
    };
    let stable_source = test_source(flow, runtime.layout.cols());
    let stable = prepare_test_source_for_current_area(&runtime, &stable_source);
    assert_eq!(stable.selection.start_line, 0);
    install_stable_anchor_for_test(
        &mut runtime,
        flow,
        stable.selection,
        0,
        stable.cursor.row,
        stable.cursor.col,
        92,
    );

    runtime.layout = transcript_test_layout(5, 10, 3);
    let attempt_source = test_source(flow, runtime.layout.cols());
    let mut attempt = prepare_test_source_for_current_area(&runtime, &attempt_source);
    let attempt_facts = runtime.plan_transcript_scroll(&attempt);
    assert_eq!(attempt_facts.semantic_rows, 2);
    commit_prepared_accepting_for_test(
        &mut runtime,
        &attempt_source,
        &mut attempt,
        1,
        crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
    )
    .expect("enter renderer-derived semantic recovery");

    runtime.layout = transcript_test_layout(5, 10, 2);
    let deferred_source = test_source(flow, runtime.layout.cols());
    let mut deferred = prepare_test_source_for_current_area(&runtime, &deferred_source);
    assert_eq!(deferred.selection.start_line, 1);
    assert_eq!(deferred.selection.partial_skip_rows, 0);
    let deferred_facts = runtime.plan_transcript_scroll(&deferred);
    assert_eq!(deferred_facts.semantic_rows, 1);
    assert_eq!(deferred_facts.planned_rows, 0);
    assert!(deferred_facts.recovery_projection_deferred);
    let deferred_transition = commit_prepared_accepting_for_test(
        &mut runtime,
        &deferred_source,
        &mut deferred,
        0,
        crate::terminal_diff::ShadowCommitState::Committed,
    )
    .expect("commit deferred recovery projection");
    assert!(deferred_transition.document_append.is_empty());
    assert!(deferred_transition.recovery_projection_deferred);
    assert_eq!(deferred_transition.visual_offset, 3);

    let recovering = runtime.transcript_commit_diagnostic();
    assert_eq!(recovering.state, TranscriptCommitDiagnosticState::Recovering);
    assert_eq!(recovering.remaining_inline_rows, 1);
    assert_eq!(recovering.visual_offset, 1);

    runtime.layout = transcript_test_layout(5, 10, 3);
    let recovery_source = test_source(flow, runtime.layout.cols());
    let mut recovery = prepare_test_source_for_current_area(&runtime, &recovery_source);
    let recovery_facts = runtime.plan_transcript_scroll(&recovery);
    assert_eq!(recovery_facts.semantic_rows, 1);
    assert_eq!(recovery_facts.planned_rows, 1);
    assert!(!recovery_facts.recovery_projection_deferred);
    let recovery_transition = commit_prepared_accepting_for_test(
        &mut runtime,
        &recovery_source,
        &mut recovery,
        1,
        crate::terminal_diff::ShadowCommitState::Committed,
    )
    .expect("complete deferred recovery");
    assert!(recovery_transition.document_append.is_empty());
    assert!(!recovery_transition.recovery_projection_deferred);
    assert_eq!(recovery_transition.visual_offset, 2);
    assert_eq!(recovery_transition.selection.start_line, 0);
    assert_eq!(recovery_transition.selection.partial_skip_rows, 2);
    assert_eq!((recovery_transition.cursor_row, recovery_transition.cursor_col), (3, 1));

    let settled = runtime.transcript_commit_diagnostic();
    assert_eq!(settled.state, TranscriptCommitDiagnosticState::Stable);
    assert_eq!(settled.remaining_inline_rows, 0);
    assert_eq!(settled.visual_offset, 2);
    let projection = runtime
        .stable_transcript_projection_for_flow(flow)
        .expect("stable recovery projection");
    assert_eq!(projection.selection.start_line, 0);
    assert_eq!(projection.selection.partial_skip_rows, 2);
    assert_eq!(projection.occupied_last_row, 3);
}

#[test]
fn committed_deferred_shrink_installs_target_geometry_before_recovery_stabilizes() {
    let stable_flow = b"0\n1\n2\n3";
    let attempt_flow = b"0\n1\n2\n3\n4\n5\n6\n7\n8\n9";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(5, 10, 8),
        ..TranscriptRuntime::default()
    };
    runtime.viewport.owned_top_row = 5;
    install_stable_anchor_for_test(
        &mut runtime,
        stable_flow,
        ViewportSelection {
            top_row: 5,
            bottom_row: 8,
            last_visible_row: 8,
            ..test_selection(0)
        },
        0,
        8,
        1,
        401,
    );
    let stable_layout = runtime.committed_frame_layout;

    let attempt_source = test_source(attempt_flow, runtime.layout.cols());
    let mut attempt = prepare_test_source_for_current_area(&runtime, &attempt_source);
    let attempt_facts = runtime.plan_transcript_scroll(&attempt);
    assert_eq!(attempt_facts.semantic_rows, 6);
    commit_prepared_accepting_for_test(
        &mut runtime,
        &attempt_source,
        &mut attempt,
        5,
        crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
    )
    .expect("enter partial recovery");
    assert_eq!(runtime.committed_frame_layout, stable_layout);
    assert_eq!(runtime.viewport.owned_top_row, 1);
    let partial = runtime.transcript_commit_diagnostic();
    assert_eq!(partial.state, TranscriptCommitDiagnosticState::Recovering);
    assert_eq!(partial.remaining_inline_rows, 5);
    assert_eq!(partial.visual_offset, 1);

    runtime.layout = transcript_test_layout(5, 10, 2);
    let deferred_source = test_source(attempt_flow, runtime.layout.cols());
    let mut deferred = prepare_test_source_for_current_area(&runtime, &deferred_source);
    let deferred_facts = runtime.plan_transcript_scroll(&deferred);
    assert_eq!(deferred_facts.semantic_rows, 5);
    assert_eq!(deferred_facts.planned_rows, 0);
    assert!(deferred_facts.recovery_projection_deferred);

    let deferred_transition = commit_prepared_accepting_for_test(
        &mut runtime,
        &deferred_source,
        &mut deferred,
        0,
        crate::terminal_diff::ShadowCommitState::Committed,
    )
    .expect("commit deferred target geometry");
    assert!(deferred_transition.document_append.is_empty());
    let target_layout = deferred_transition.target_layout;

    let recovering = runtime.transcript_commit_diagnostic();
    assert_eq!(recovering.state, TranscriptCommitDiagnosticState::Recovering);
    assert_eq!(recovering.remaining_inline_rows, 5);
    assert_eq!(recovering.visual_offset, 1);
    assert_eq!(runtime.store.transcript, stable_flow);
    assert!(runtime.stable_transcript_projection_for_flow(attempt_flow).is_none());
    assert_eq!(runtime.committed_frame_layout, target_layout);
}

#[test]
fn lifecycle_progress_and_terminal_strict_writes_preserve_the_committed_source() {
    enum Mutation {
        ProgressReplacement,
        TerminalReplacement,
    }
    let cases = [
        ("progress replacement", Mutation::ProgressReplacement, true),
        ("terminal replacement", Mutation::TerminalReplacement, true),
    ];

    for (label, mutation, preserves_anchor) in cases {
        let mut runtime = TranscriptRuntime {
            layout: transcript_test_layout(40, 8, 4),
            ..TranscriptRuntime::default()
        };
        runtime.append_raw_transcript_entry_classified(
            b"pre 0\npre 1\npre 2\npre 3\npre 4\npre 5\n",
            RawEntryClass::SubagentStatus,
        );
        let id = lifecycle_id(1, "strict-anchor");
        runtime
            .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
                id: id.clone(),
                presentation_group: None,
                reconciles: None,
                tool_name: ToolName::new("read_file").expect("tool name"),
                activity_kind: ToolActivityKind::Read,
                arguments_json: None,
                place_after_current_transcript: false,
                resolved_display_target: None,
            }))
            .expect("lifecycle starts");
        let flow = runtime.prepare_transcript_source(None).bytes;
        install_stable_anchor_for_test(&mut runtime, &flow, test_selection(0), 0, 4, 1, 1);

        match mutation {
            Mutation::ProgressReplacement => {
                runtime
                    .apply_tool_lifecycle_preserving_normal_buffer_anchor(ToolLifecycleEvent::Progress {
                        id,
                        text: "Reading updated".to_owned(),
                    })
                    .expect("progress replacement");
            }
            Mutation::TerminalReplacement => {
                runtime
                    .apply_tool_lifecycle_preserving_normal_buffer_anchor(ToolLifecycleEvent::Terminal(FinishedTool {
                        id,
                        outcome: ToolOutcome::new(ToolOutcomeKind::Completed, "Read complete"),
                        result: None,
                        result_memory: None,
                        command_artifact_handle: None,
                    }))
                    .expect("terminal replacement");
            }
        }

        assert_eq!(
            matches!(runtime.transcript_commit_state, TranscriptCommitState::Stable(_)),
            preserves_anchor,
            "{label}"
        );
    }
}

#[test]
fn noncontiguous_command_rows_survive_consolidation_folding_and_pruning() {
    let mut consolidated = TranscriptRuntime::default();
    consolidated.append_raw_transcript_entry_classified(b"before\n", RawEntryClass::SubagentStatus);
    consolidated
        .write_command_output_chunk(Styles::default(), Stream::Stdout, b"command-one\n", true)
        .expect("first command row");
    consolidated.append_raw_transcript_entry_classified(b"intervening\n", RawEntryClass::SubagentStatus);
    consolidated
        .write_command_output_chunk(Styles::default(), Stream::Stdout, b"command-two\n", true)
        .expect("second command row");
    consolidated.append_raw_transcript_entry_classified(b"after\n", RawEntryClass::SubagentStatus);
    consolidated
        .flush_command_output_summary(Styles::default(), true)
        .expect("consolidation");
    let source = consolidated.prepare_transcript_source(None).bytes;
    let positions = [
        b"before".as_slice(),
        b"command-one",
        b"intervening",
        b"command-two",
        b"after",
    ]
    .map(|needle| {
        source
            .windows(needle.len())
            .position(|window| window == needle)
            .expect("ordered row")
    });
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));

    let mut folded = TranscriptRuntime::default();
    for index in 0..5 {
        folded
            .write_command_output_chunk(
                Styles::default(),
                Stream::Stdout,
                format!("visible-{index}\n").as_bytes(),
                true,
            )
            .expect("visible command row");
    }
    folded.append_raw_transcript_entry_classified(b"fold-separator\n", RawEntryClass::SubagentStatus);
    folded
        .write_command_output_chunk(Styles::default(), Stream::Stdout, b"folded-tail\n", true)
        .expect("folded command row");
    folded
        .flush_command_output_summary(Styles::default(), true)
        .expect("folding");
    let folded_source = folded.prepare_transcript_source(None).bytes;
    let separator = folded_source
        .windows(b"fold-separator".len())
        .position(|window| window == b"fold-separator")
        .expect("separator retained");
    let hint = folded_source
        .windows(b"line more".len())
        .position(|window| window == b"line more")
        .expect("fold hint");
    assert!(separator < hint);
    assert!(!contains_bytes(&folded_source, b"folded-tail"));

    let mut pruned = TranscriptRuntime::default();
    let status_entry_id = pruned.store.append_pinned_tool_status_atomic(b"ran range command\n");
    pruned
        .write_command_output_chunk(Styles::default(), Stream::Stdout, b"range-0\nrange-1\n", true)
        .expect("first range");
    pruned.append_raw_transcript_entry_classified(b"range-separator\n", RawEntryClass::SubagentStatus);
    pruned
        .write_command_output_chunk(Styles::default(), Stream::Stdout, b"range-2\nrange-3\n", true)
        .expect("second range");
    pruned
        .flush_command_output_summary(Styles::default(), true)
        .expect("close range block");
    pruned.attach_historical_tool_detail_after_command_output(
        status_entry_id,
        &historical_call("ranges", "run_command", r#"{"command":"printf ranges"}"#),
        ToolActivityKind::Command,
        &historical_result(
            "ranges",
            "run_command",
            PersistedToolStatus::Success,
            "range-0\nrange-1\nrange-2\nrange-3\n",
        ),
    );
    while !pruned.store.command.command_output_blocks[0].lines.is_empty() {
        assert!(command_output_runtime::trim_retained_command_output_line(
            &mut pruned.store.command,
            0,
            0,
        ));
    }
    assert_eq!(pruned.store.command.command_output_blocks[0].pruned_ranges.len(), 2);
    let retained_before = pruned.store.retained_structured_bytes();
    pruned.store.max_retained_transcript_bytes = retained_before - 1;
    pruned.enforce_structured_retention(None);
    let ranges = &pruned.store.command.command_output_blocks[0].pruned_ranges;
    assert_eq!(ranges.len(), 1);
    assert_eq!((ranges[0].start_record, ranges[0].end_record), (0, 4));
}

#[test]
fn production_command_pruning_preserves_deferred_full_replay_around_a_notice() {
    let mut runtime = TranscriptRuntime::default();
    let status_entry_id = runtime.store.append_pinned_tool_status_atomic(b"ran ordered command\n");
    runtime
        .write_command_output_chunk(Styles::default(), Stream::Stdout, b"r-output\n", true)
        .expect("first command row");
    runtime.append_raw_transcript_entry_classified(b"intervening-notice\n", RawEntryClass::SubagentStatus);
    runtime
        .write_command_output_chunk(Styles::default(), Stream::Stdout, b"s-output\n", true)
        .expect("second command row");
    runtime
        .flush_command_output_summary(Styles::default(), true)
        .expect("close command block");
    runtime.attach_historical_tool_detail_after_command_output(
        status_entry_id,
        &historical_call(
            "ordered-output",
            "run_command",
            r#"{"command":"printf ordered-output"}"#,
        ),
        ToolActivityKind::Command,
        &historical_result(
            "ordered-output",
            "run_command",
            PersistedToolStatus::Success,
            "exit_code=0\n<stdout>\nr-output\ns-output\n</stdout>\n",
        ),
    );

    let pruned_source_entry_id = runtime.store.command.command_output_blocks[0].lines[1]
        .entry_id
        .expect("second command source");
    assert!(command_output_runtime::trim_retained_command_output_line(
        &mut runtime.store.command,
        0,
        1,
    ));
    assert!(command_output_runtime::sync_command_output_block_entries(
        &mut runtime.store.command,
    ));
    runtime.store.rebuild_transcript_cache_after_structured_rewrite();
    assert_eq!(
        runtime.store.command.command_output_blocks[0].pruned_ranges,
        vec![command_output_runtime::CommandOutputPrunedRange {
            anchor_entry_id: pruned_source_entry_id,
            start_record: 1,
            end_record: 2,
        }]
    );

    let compact = runtime.prepare_transcript_source(None).bytes;
    let compact_output = byte_position(&compact, b"r-output");
    let compact_notice = byte_position(&compact, b"intervening-notice");
    let compact_hint = byte_position(&compact, b"1 line more");
    assert!(compact_output < compact_notice);
    assert!(compact_notice < compact_hint);
    assert!(!contains_bytes(&compact, b"s-output"));

    runtime.transcript_depth = TranscriptDepth::Full;
    let mut projection = runtime.build_full_transcript_projection(None).expect("full projection");
    let full = block_on(full_transcript_screen::render_projection_viewport_source(
        &mut projection,
        None,
        None,
        runtime.layout.cols(),
        64,
        0,
    ))
    .expect("full viewport");
    let full_output_0 = byte_position(&full, b"r-output");
    let full_notice = byte_position(&full, b"intervening-notice");
    let full_output_1 = byte_position(&full, b"s-output");
    assert!(full_output_0 < full_notice);
    assert!(full_notice < full_output_1);
}

#[test]
fn production_all_pruned_command_keeps_process_and_hint_at_final_anchor() {
    let mut runtime = TranscriptRuntime::default();
    let status_entry_id = runtime
        .store
        .append_pinned_tool_status_atomic(b"ran all-pruned command\n");
    runtime
        .write_command_output_chunk(Styles::default(), Stream::Stdout, b"pruned-0\n", true)
        .expect("first command row");
    runtime.append_raw_transcript_entry_classified(b"pruned-separator\n", RawEntryClass::SubagentStatus);
    runtime
        .write_command_output_chunk(Styles::default(), Stream::Stdout, b"pruned-1\n", true)
        .expect("second command row");
    runtime
        .flush_command_output_summary(Styles::default(), true)
        .expect("close command block");
    let mut result = historical_result(
        "all-pruned",
        "run_command",
        PersistedToolStatus::Success,
        "exit_code=7\n<stdout>\npruned-0\npruned-1\n</stdout>\n",
    );
    result.memory = result
        .memory
        .ending(trogonai_harness_types::CommandProcessOutcome::Exited { code: 7 });
    runtime.attach_historical_tool_detail_after_command_output(
        status_entry_id,
        &historical_call("all-pruned", "run_command", r#"{"command":"printf all-pruned"}"#),
        ToolActivityKind::Command,
        &result,
    );
    let final_anchor = runtime.store.command.command_output_blocks[0].lines[1]
        .entry_id
        .expect("final command anchor");

    for _ in 0..2 {
        assert!(command_output_runtime::trim_retained_command_output_line(
            &mut runtime.store.command,
            0,
            0,
        ));
    }
    let block = &runtime.store.command.command_output_blocks[0];
    assert!(block.lines.is_empty());
    assert_eq!(block.pruned_ranges.len(), 2);
    assert!(command_output_runtime::sync_command_output_block_entries(
        &mut runtime.store.command,
    ));
    runtime.store.rebuild_transcript_cache_after_structured_rewrite();

    let anchor = runtime
        .entries()
        .iter()
        .find(|entry| entry.id() == final_anchor)
        .expect("final command anchor is retained");
    let TranscriptEntry::RawBytes { bytes, .. } = anchor else {
        panic!("command anchor must be raw bytes");
    };
    assert!(contains_bytes(bytes, b"exit code 7"));
    assert!(contains_bytes(bytes, b"2 lines more"));

    let compact = runtime.prepare_transcript_source(None).bytes;
    let separator = byte_position(&compact, b"pruned-separator");
    let process = byte_position(&compact, b"exit code 7");
    let hint = byte_position(&compact, b"2 lines more");
    assert!(separator < process);
    assert!(process < hint);
    assert!(!contains_bytes(&compact, b"pruned-0"));
    assert!(!contains_bytes(&compact, b"pruned-1"));
}

#[test]
fn production_command_detail_retargets_when_its_first_split_source_is_pruned() {
    let mut runtime = TranscriptRuntime::default();
    let id = lifecycle_id(3, "split-prune");
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
            id: id.clone(),
            presentation_group: None,
            reconciles: None,
            tool_name: ToolName::new("run_command").expect("tool name"),
            activity_kind: ToolActivityKind::Command,
            arguments_json: Some(r#"{"command":"printf split"}"#.to_owned()),
            place_after_current_transcript: false,
            resolved_display_target: None,
        }))
        .expect("command lifecycle starts");
    runtime
        .write_command_output_chunk_for_lifecycle(Styles::default(), Some(&id), Stream::Stdout, b"command-one\n", true)
        .expect("first command row");
    runtime.append_raw_transcript_entry_classified(b"intervening\n", RawEntryClass::SubagentStatus);
    runtime
        .write_command_output_chunk_for_lifecycle(Styles::default(), Some(&id), Stream::Stdout, b"command-two\n", true)
        .expect("second command row");
    runtime
        .flush_command_output_summary_for_lifecycle(Styles::default(), Some(&id), true)
        .expect("command output closes");
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::Terminal(FinishedTool {
            id: id.clone(),
            outcome: ToolOutcome::new(ToolOutcomeKind::Completed, "Ran printf split"),
            result: None,
            result_memory: None,
            command_artifact_handle: None,
        }))
        .expect("command lifecycle finishes");

    let status_entry_id = runtime
        .tool_activity_record(&id)
        .expect("command activity record")
        .entry
        .get();
    let block = &runtime.store.command.command_output_blocks[0];
    let first_source_id = block.source_entry_ids[0];
    let second_source_id = block.source_entry_ids[1];
    assert_eq!(
        runtime
            .tool_detail_for_entry(status_entry_id)
            .expect("command detail")
            .command_output_entry_id,
        Some(first_source_id)
    );

    let first_index = runtime
        .store
        .command
        .entries
        .iter()
        .position(|entry| entry.id() == first_source_id)
        .expect("first source entry");
    runtime.store.command.entries.remove(first_index);
    runtime.enforce_structured_retention(Some(second_source_id));

    assert_eq!(
        runtime.store.command.command_output_blocks[0].entry_id,
        Some(second_source_id)
    );
    assert_eq!(
        runtime
            .tool_detail_for_entry(status_entry_id)
            .expect("retargeted detail")
            .command_output_entry_id,
        Some(second_source_id)
    );
    assert_eq!(
        runtime.detail_entry_id_for_command_output_source(second_source_id),
        Some(status_entry_id)
    );
}

#[test]
fn end_to_end_finality_holds_then_releases_after_the_turn_fence() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(60, 10, 4),
        ..TranscriptRuntime::default()
    };
    for index in 0..6 {
        runtime.append_raw_transcript_entry(format!("context {index:02}\n").as_bytes());
    }
    let mut source = runtime.prepare_transcript_source(None);
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    commit_prepared_for_test(&mut runtime, &source, &mut prepared).expect("base commit");

    for call in ["first", "second", "third", "fourth"] {
        apply_completed_read_for_finality_test(
            &mut runtime,
            2,
            call,
            Some(ToolPresentationGroupId::new(TurnId::new(2), StepId::new(1))),
        );
    }
    runtime.finish_lifecycle_batch().expect("unfenced batch");
    source = runtime.prepare_transcript_source(None);
    prepared = prepare_test_source_for_current_area(&runtime, &source);
    commit_prepared_for_test(&mut runtime, &source, &mut prepared).expect("held commit");

    let quiet = runtime.plan_transcript_scroll(&prepared);
    assert!(quiet.finality_hold);
    assert_eq!(quiet.semantic_rows, 0);

    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::TurnFinished(TurnFinished {
            turn: TurnId::new(2),
            outcome: TurnPresentationOutcome::Completed,
        }))
        .expect("turn fence");
    runtime.finish_lifecycle_batch().expect("fenced cleanup");
    assert_eq!(runtime.finalized_tool_turn_watermark(), TurnId::new(2));

    let mut released = 0;
    for _ in 0..2 {
        source = runtime.prepare_transcript_source(None);
        prepared = prepare_test_source_for_current_area(&runtime, &source);
        released += runtime.plan_transcript_scroll(&prepared).semantic_rows;
        commit_prepared_for_test(&mut runtime, &source, &mut prepared).expect("post-fence frame");
    }
    assert!(released > 0);
}

#[test]
fn staged_wrapped_projection_clips_flow_and_geometry_at_one_boundary() {
    let flow = b"base\nabcdefghijklmnopqrst";
    let runtime = TranscriptRuntime {
        layout: transcript_test_layout(5, 8, 4),
        ..TranscriptRuntime::default()
    };
    let source = test_source(flow, runtime.layout.cols());
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    let projection = transcript_painter::stage_prepared_transcript_for_visual_offset(
        runtime.layout,
        &mut prepared,
        FrameRect { top: 1, bottom: 2 },
        2,
    )
    .expect("stage wrapped projection");

    assert_eq!(projection.flow_end, Some(b"base\n".len() + 15));
    assert_eq!(
        (
            prepared.selection.start_line,
            prepared.selection.partial_skip_rows,
            prepared.cursor.row,
            prepared.cursor.col,
        ),
        (1, 1, 3, 1)
    );

    let shadow = Grid::new(runtime.layout.cols(), runtime.layout.rows()).expect("grid");
    let mut plan = test_paint_plan(&runtime, prepared.selection);
    plan.viewport = prepared.selection;
    let mut surface = FrameSurface::from_shadow(plan, &shadow).expect("surface");
    runtime
        .paint_prepared_transcript_into_surface(&mut surface, &prepared)
        .expect("paint staged projection");
    let target = surface.copy_to_target_grid().expect("target grid");
    let mut row = String::new();
    target.row_text_trimmed(1, &mut row);
    assert_eq!(row, "fghij");
    row.clear();
    target.row_text_trimmed(2, &mut row);
    assert_eq!(row, "klmno");
    assert_eq!(target.cursor_row(), 3);
}

#[test]
fn width_change_never_compares_semantic_offsets_across_projections() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };
    install_stable_anchor_for_test(&mut runtime, b"stable", test_selection(4), 4, 3, 1, 42);
    runtime.layout = transcript_test_layout(10, 8, 4);

    let source = test_source(b"stable", runtime.layout.cols());
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    prepared.line_visual_rows = vec![1; 16];
    prepared.selection = test_selection(9);
    let facts = runtime.plan_transcript_scroll(&prepared);
    assert!(facts.source_compatible);
    assert_eq!(facts.semantic_rows, 0);
    assert_eq!(facts.planned_rows, 0);
}

#[test]
fn uncommitted_append_retries_from_the_stable_source_endpoint() {
    let stable_flow = b"base\n";
    let grown_flow = b"base\n0\n1\n2\n3\n4";
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(20, 8, 4),
        ..TranscriptRuntime::default()
    };
    let stable_source = test_source(stable_flow, runtime.layout.cols());
    let stable = prepare_test_source_for_current_area(&runtime, &stable_source);
    install_stable_anchor_for_test(
        &mut runtime,
        stable_flow,
        stable.selection,
        0,
        stable.cursor.row,
        stable.cursor.col,
        413,
    );

    let first_source = test_source(grown_flow, runtime.layout.cols());
    let mut first = prepare_test_source_for_current_area(&runtime, &first_source);
    let facts = runtime.plan_transcript_scroll(&first);
    let scroll_plan = frame_scroll_plan::merge(
        runtime.layout.rows(),
        runtime.viewport.owned_top_row,
        0,
        u32::from(facts.planned_rows),
    );
    let mut plan = test_paint_plan(&runtime, first.selection);
    let mut transition = resolve_and_seal_transcript_transition_for_test(
        &mut runtime,
        &first_source,
        &mut first,
        CommittedLayoutSnapshot::from_paint_plan(plan),
        &mut plan,
        scroll_plan,
    )
    .expect("first append transition");
    assert_eq!(transition.document_append.bytes, b"0\r\n1\r\n2\r\n3\r\n4");
    runtime.consume_transcript_transition(
        &mut transition,
        FrameCommitResult {
            bytes_written: 1,
            changed_cells: 0,
            full_repaint: false,
            terminal_scroll_rows_committed: 0,
            scroll_commit_receipt: None,
            scroll_attribution: FrameScrollAttribution::default(),
            document_append_committed: false,
            committed_cursor_row: stable.cursor.row,
            committed_cursor_col: stable.cursor.col,
            committed_cursor_visible: true,
            shadow_state: crate::terminal_diff::ShadowCommitState::TerminalPartialWrite,
            next_invalidation: FrameInvalidationSet::empty(),
        },
    );

    let retry_source = test_source(grown_flow, runtime.layout.cols());
    let mut retry = prepare_test_source_for_current_area(&runtime, &retry_source);
    let retry_facts = runtime.plan_transcript_scroll(&retry);
    let retry_scroll = frame_scroll_plan::merge(
        runtime.layout.rows(),
        runtime.viewport.owned_top_row,
        0,
        u32::from(retry_facts.planned_rows),
    );
    let mut retry_plan = test_paint_plan(&runtime, retry.selection);
    let retry_transition = resolve_and_seal_transcript_transition_for_test(
        &mut runtime,
        &retry_source,
        &mut retry,
        CommittedLayoutSnapshot::from_paint_plan(retry_plan),
        &mut retry_plan,
        retry_scroll,
    )
    .expect("retry append transition");
    assert_eq!(retry_transition.document_append.bytes, b"0\r\n1\r\n2\r\n3\r\n4");
}

#[test]
fn tail_capped_folded_fallback_rebases_indices_and_drops_removed_summaries() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(40, 10, 6),
        transcript_depth: TranscriptDepth::Full,
        ..TranscriptRuntime::default()
    };
    runtime.store.transcript = b"removed-summary\nretained-summary".to_vec();
    runtime
        .store
        .command
        .folded_command_blocks
        .push(command_output_runtime::FoldedCommandBlock {
            summary_transcript_index: 1,
            lines: vec![command_output_runtime::CommandOutputLine {
                text: b"removed-output".to_vec(),
                ..Default::default()
            }],
            ..Default::default()
        });
    runtime
        .store
        .command
        .folded_command_blocks
        .push(command_output_runtime::FoldedCommandBlock {
            summary_transcript_index: 2,
            lines: vec![command_output_runtime::CommandOutputLine {
                text: b"retained-output".to_vec(),
                ..Default::default()
            }],
            ..Default::default()
        });

    runtime.store.max_transcript_bytes = b"retained-summary".len() + 1;
    let source = runtime.prepare_transcript_source(None);
    assert_eq!(source.bytes, b"retained-summary");
    assert_eq!(source.folded_summary_indices, [0, 1]);
    let prepared = prepare_test_source_for_current_area(&runtime, &source);
    assert_eq!(prepared.total_lines, 1);
    assert!(matches!(
        &prepared.visible_lines[0],
        PreparedVisibleLine::Folded { text, .. } if text == b"retained-output"
    ));

    runtime.store.max_transcript_bytes = 4;
    let partial = runtime.prepare_transcript_source(None);
    assert_eq!(partial.bytes, b"mary");
    assert_eq!(partial.folded_summary_indices, [0, 0]);
    let partial_paint = prepare_test_source_for_current_area(&runtime, &partial);
    assert_eq!(partial_paint.total_lines, 1);
    assert!(matches!(
        partial_paint.visible_lines[0],
        PreparedVisibleLine::Transcript { .. }
    ));
}

#[test]
fn append_only_growth_preserves_anchor_but_tail_replacement_invalidates_it() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(40, 12, 8),
        ..TranscriptRuntime::default()
    };
    runtime.write_transcript(b"stable", true);
    let stable_flow = runtime.store.transcript.clone();
    install_stable_anchor_for_test(&mut runtime, &stable_flow, test_selection(0), 0, 1, 7, 19);

    runtime.write_transcript(b" append", true);
    assert_eq!(
        runtime.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Stable
    );
    assert!(
        runtime
            .stable_transcript_projection_for_flow(&runtime.store.transcript)
            .is_some()
    );

    let tail_id = runtime.entries().last().expect("tail entry").id();
    assert!(runtime.update_raw_bytes_entry(tail_id, b" append extended"));
    assert_eq!(
        runtime.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Invalid
    );
}

#[test]
fn recorded_prompt_card_renders_immediately_and_reconstructively() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(48, 12, 8),
        ..TranscriptRuntime::default()
    };
    let prompt = "run one\n---\nrun two";
    runtime
        .write_user_prompt_card(UserTurn::new(prompt), true, &[])
        .expect("record prompt card");
    let immediate = runtime.store.transcript.clone();
    assert!(contains_bytes(&immediate, b"run one"));
    assert!(contains_bytes(&immediate, b"run two"));
    assert_eq!(
        runtime
            .entries()
            .iter()
            .filter(|entry| matches!(entry, TranscriptEntry::UserTurn { .. }))
            .count(),
        1
    );

    runtime.store.transcript = b"poisoned".to_vec();
    runtime.reconstructive_paint();
    assert_eq!(runtime.store.transcript, immediate);
    assert!(runtime.viewport.viewport_clear_pending);
}

#[test]
fn visible_recorded_command_output_preserves_a_capped_canonical_anchor() {
    let styles = Styles {
        dim_style: b"\x1b[2m",
        reset_style: b"\x1b[0m",
        ..Styles::default()
    };
    let mut admission = TranscriptRuntime {
        layout: transcript_test_layout(48, 12, 8),
        store: TranscriptStore::new(64, usize::MAX),
        ..TranscriptRuntime::default()
    };
    admission.store.append_pinned_tool_status_atomic(
        b"canonical command status prefix extends beyond the capped cache\nretained status tail\n",
    );
    let admission_source = admission.prepare_transcript_source(None);
    let admission_prepared = prepare_test_source_for_current_area(&admission, &admission_source);
    install_stable_anchor_for_test(
        &mut admission,
        &admission_source.bytes,
        admission_prepared.selection,
        admission_prepared.source_visual_offset(),
        admission_prepared.cursor.row,
        admission_prepared.cursor.col,
        1,
    );
    let admission_commit = admission.transcript_commit_diagnostic();
    admission.store.max_retained_transcript_bytes = admission.store.retained_structured_bytes() + 512;
    admission
        .write_command_output_chunk(styles, Stream::Stdout, b"visible\n", true)
        .expect("visible command output");
    assert_eq!(admission.transcript_commit_diagnostic(), admission_commit);
    assert!(
        admission
            .prepare_transcript_source(None)
            .bytes
            .starts_with(&admission_source.bytes)
    );
}

#[test]
fn visible_overflow_after_a_committed_frame_does_not_move_the_viewport() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(40, 12, 8),
        has_painted_transcript: true,
        has_committed_frame: true,
        ..TranscriptRuntime::default()
    };
    runtime.viewport.owned_top_row = 4;
    runtime.viewport.viewport_top_row = 4;
    runtime.store.cursor_row = 8;

    runtime.write_transcript(b"overflow\n", true);

    assert_eq!(runtime.viewport.owned_top_row, 4);
    assert_eq!(runtime.viewport.viewport_top_row, 4);
}

#[test]
fn staged_soft_wrapped_presentation_resumes_across_committed_projections() {
    let cols = 8;
    let stable_flow = b"base\n";
    let filler_rows = usize::from(u16::MAX) - 3;
    let open = b"\x1b[1;31m\x1b[9m\x1b]8;id=trogonai-42;https://staged.example\x1b\\";
    let close = b"\x1b]8;;\x1b\\\x1b[29m\x1b[0m";
    let expected_resume = b"\x1b[0m\x1b[1m\x1b[9m\x1b[31m\x1b]8;id=trogonai-42;https://staged.example\x1b\\";
    let mut grown = Vec::new();
    grown.extend_from_slice(stable_flow);
    for _ in 0..filler_rows {
        grown.extend_from_slice(b"x\n");
    }
    grown.extend_from_slice(open);
    for symbol in b"0123456789A" {
        grown.extend(std::iter::repeat_n(*symbol, usize::from(cols)));
    }
    grown.extend_from_slice(close);

    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(cols, 8, 4),
        ..TranscriptRuntime::default()
    };
    let stable_source = test_source(stable_flow, cols);
    let stable = prepare_test_source_for_current_area(&runtime, &stable_source);
    install_stable_anchor_for_test(
        &mut runtime,
        stable_flow,
        stable.selection,
        0,
        stable.cursor.row,
        stable.cursor.col,
        414,
    );

    let source = test_source(&grown, cols);
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    let facts = runtime.plan_transcript_scroll(&prepared);
    assert_eq!(facts.planned_rows, u16::MAX);
    let first = commit_prepared_accepting_for_test(
        &mut runtime,
        &source,
        &mut prepared,
        u16::MAX,
        crate::terminal_diff::ShadowCommitState::Committed,
    )
    .expect("first staged projection");
    let first_end = first.materialized.flow_len.expect("exact staged endpoint");
    assert!(first_end < grown.len());

    let TranscriptCommitState::Recovering(receipt) = &runtime.transcript_commit_state else {
        panic!("staged projection remains recovering");
    };
    assert!(receipt.presentation_valid);
    assert_eq!(receipt.materialized_flow_len, Some(first_end));

    let retry_source = test_source(&grown, cols);
    let mut retry_prepared = prepare_test_source_for_current_area(&runtime, &retry_source);
    let retry_facts = runtime
        .prepare_transcript_scroll_facts_for_frame(&retry_source, &mut retry_prepared, false, false)
        .expect("retry facts");
    let retry_scroll = frame_scroll_plan::merge(
        runtime.layout.rows(),
        runtime.viewport.owned_top_row,
        0,
        u32::from(retry_facts.planned_rows),
    );
    let mut retry_plan = test_paint_plan(&runtime, retry_prepared.selection);
    let retry = resolve_and_seal_transcript_transition_for_test(
        &mut runtime,
        &retry_source,
        &mut retry_prepared,
        CommittedLayoutSnapshot::from_paint_plan(retry_plan),
        &mut retry_plan,
        retry_scroll,
    )
    .expect("retry staged projection");
    assert!(retry.document_append.bytes.starts_with(expected_resume));
    assert_eq!(retry.materialized.flow_len, Some(grown.len()));
}

#[test]
fn command_output_consolidation_preserves_the_committed_prompt_anchor() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(80, 12, 8),
        ..TranscriptRuntime::default()
    };
    runtime
        .write_user_prompt_card(UserTurn::new("give me a table of my system information"), true, &[])
        .expect("prompt");
    for index in 0..18 {
        runtime.append_raw_transcript_entry(format!("SYSTEM OUTPUT {:02}\n", index + 1).as_bytes());
    }
    let assistant = runtime.append_assistant_turn_entry();
    for index in 0..24 {
        runtime
            .lookup_assistant_segments(assistant)
            .expect("assistant")
            .text
            .extend_from_slice(format!("assistant table row {}\n", index + 1).as_bytes());
    }
    let source = runtime.prepare_transcript_source(None);
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    commit_prepared_for_test(&mut runtime, &source, &mut prepared).expect("live commit");

    let output_ids: Vec<u32> = runtime.entries()[1..19].iter().map(TranscriptEntry::id).collect();
    runtime
        .store
        .command
        .entries
        .retain(|entry| !output_ids.contains(&entry.id()));
    runtime.append_raw_transcript_entry(b"SYSTEM OUTPUT 01\n... 16 command lines folded\nSYSTEM OUTPUT 18\n");
    runtime.store.rebuild_transcript_cache_from_entries();
    runtime.reconcile_after_retained_mutation(&output_ids, "command output consolidation");
    assert_eq!(
        runtime.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Invalid
    );

    runtime.write_transcript_classified(b"permission accepted\n", true, RawEntryClass::SubagentStatus);
    let second = runtime.append_assistant_turn_entry();
    for index in 0..60 {
        runtime
            .lookup_assistant_segments(second)
            .expect("assistant")
            .text
            .extend_from_slice(format!("follow-up table row {}\n", index + 1).as_bytes());
    }
    let compact = runtime.prepare_transcript_source(None);
    let compact_prepared = prepare_test_source_for_current_area(&runtime, &compact);
    let facts = runtime.plan_transcript_scroll(&compact_prepared);
    assert!(facts.recovery_rebase);
    assert_eq!(facts.planned_rows, 0);
}

#[test]
fn visible_recorded_output_survives_consolidation() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(48, 12, 8),
        store: TranscriptStore::new(64, usize::MAX),
        ..TranscriptRuntime::default()
    };
    let lifecycle = lifecycle_id(70, "visible-output");
    runtime
        .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
            id: lifecycle.clone(),
            presentation_group: None,
            reconciles: None,
            tool_name: ToolName::new("run_command").expect("tool name"),
            activity_kind: ToolActivityKind::Command,
            arguments_json: Some(r#"{"command":"printf atomic"}"#.to_owned()),
            place_after_current_transcript: false,
            resolved_display_target: None,
        }))
        .expect("command starts");
    let entry_id = runtime
        .write_recorded_command_output_chunk_atomic(Styles::default(), Some(&lifecycle), Stream::Stdout, b"visible\n")
        .expect("record output")
        .expect("entry");
    runtime.set_transcript_presentation_depth(TranscriptDepth::Full);
    runtime.retarget_full_transcript_anchor(entry_id);

    runtime
        .flush_recorded_command_output_summary_atomic(Styles::default(), Some(&lifecycle))
        .expect("consolidate");

    let block = &runtime.store.command.command_output_blocks[0];
    assert_eq!(block.entry_id, Some(entry_id));
    assert_eq!(block.source_entry_ids, vec![entry_id]);
    assert_eq!(runtime.full_transcript_anchor_entry_id(), Some(entry_id));
    runtime.set_command_output_render_policy(Styles::default());
    let _ = command_output_runtime::sync_command_output_block_entries(&mut runtime.store.command);

    let mut projection = runtime.build_full_transcript_projection(None).expect("projection");
    let projected = block_on(full_transcript_screen::render_projection_viewport_source(
        &mut projection,
        None,
        None,
        runtime.layout.cols(),
        32,
        0,
    ))
    .expect("render projection");
    assert_eq!(byte_occurrences(&projected, b"visible"), 1);
}

#[test]
fn retention_retargets_a_missing_command_output_anchor() {
    let mut runtime = TranscriptRuntime::default();
    let lifecycle = lifecycle_id(71, "retarget-output");
    runtime
        .write_recorded_command_output_chunk_atomic(
            Styles::default(),
            Some(&lifecycle),
            Stream::Stdout,
            b"pruned\nretained\n",
        )
        .expect("record output");
    let block = &runtime.store.command.command_output_blocks[0];
    let missing = block.lines[0].entry_id.expect("first entry");
    let retained = block.lines[1].entry_id.expect("second entry");
    runtime.set_transcript_presentation_depth(TranscriptDepth::Full);
    runtime.retarget_full_transcript_anchor(missing);
    runtime.store.command.entries.retain(|entry| entry.id() != missing);

    runtime
        .flush_recorded_command_output_summary_atomic(Styles::default(), Some(&lifecycle))
        .expect("consolidate");

    assert_eq!(runtime.store.command.command_output_blocks[0].entry_id, Some(retained));
    assert_eq!(runtime.full_transcript_anchor_entry_id(), Some(retained));
}

#[test]
fn recorded_consolidation_preserves_a_capped_canonical_anchor() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(48, 12, 8),
        store: TranscriptStore::new(64, usize::MAX),
        ..TranscriptRuntime::default()
    };
    runtime.write_transcript(
        b"canonical command output prefix extends beyond the capped cache\nretained command output prefix tail\n",
        true,
    );
    let lifecycle = lifecycle_id(72, "canonical-output");
    for (stream, bytes) in [(Stream::Stdout, b"one\n".as_slice()), (Stream::Stderr, b"two\n")] {
        runtime
            .write_recorded_command_output_chunk_atomic(Styles::default(), Some(&lifecycle), stream, bytes)
            .expect("record output");
    }
    let committed_source = runtime.prepare_transcript_source(None);
    let committed_prepared = prepare_test_source_for_current_area(&runtime, &committed_source);
    install_stable_anchor_for_test(
        &mut runtime,
        &committed_source.bytes,
        committed_prepared.selection,
        committed_prepared.source_visual_offset(),
        committed_prepared.cursor.row,
        committed_prepared.cursor.col,
        1,
    );
    let diagnostic = runtime.transcript_commit_diagnostic();
    let retained = runtime.store.retained_structured_bytes();

    runtime
        .flush_recorded_command_output_summary_atomic(Styles::default(), Some(&lifecycle))
        .expect("consolidate");

    assert_eq!(runtime.transcript_commit_diagnostic(), diagnostic);
    assert_eq!(runtime.store.retained_structured_bytes(), retained);
    assert_eq!(runtime.prepare_transcript_source(None).bytes, committed_source.bytes);
}

#[test]
fn consolidation_uses_strict_anchor_mode_after_retention() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(80, 12, 8),
        ..TranscriptRuntime::default()
    };
    let lifecycle = lifecycle_id(73, "retained-output");
    for bytes in [b"one\n".as_slice(), b"two\n"] {
        runtime
            .write_recorded_command_output_chunk_atomic(Styles::default(), Some(&lifecycle), Stream::Stdout, bytes)
            .expect("record output");
    }
    runtime.store.max_retained_transcript_bytes = runtime.store.retained_structured_bytes() - 1;
    install_stable_anchor_for_test(&mut runtime, b"pre-retention source\n", test_selection(0), 0, 3, 1, 91);

    runtime
        .flush_recorded_command_output_summary_atomic(Styles::default(), Some(&lifecycle))
        .expect("consolidate");

    assert!(
        runtime.store.retained_structured_bytes() <= runtime.store.max_retained_transcript_bytes,
        "retained={} cap={} lines={}",
        runtime.store.retained_structured_bytes(),
        runtime.store.max_retained_transcript_bytes,
        runtime.store.command.command_output_blocks[0].lines.len(),
    );
    assert!(runtime.store.command.command_output_blocks[0].lines.len() < 2);
    assert_eq!(
        runtime.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Invalid
    );
}

#[test]
fn untrimmed_pinned_status_replacement_preserves_anchor_through_scroll() {
    let mut runtime = TranscriptRuntime {
        layout: transcript_test_layout(40, 8, 4),
        ..TranscriptRuntime::default()
    };
    runtime.append_raw_transcript_entry_classified(
        b"pre 0\npre 1\npre 2\npre 3\npre 4\npre 5\n",
        RawEntryClass::SubagentStatus,
    );
    let entry_id = runtime.store.append_pinned_tool_status_atomic(b"pending\n");
    let initial = runtime.prepare_transcript_source(None);
    let initial_prepared = prepare_test_source_for_current_area(&runtime, &initial);
    install_stable_anchor_for_test(
        &mut runtime,
        &initial.bytes,
        initial_prepared.selection,
        0,
        initial_prepared.cursor.row,
        initial_prepared.cursor.col,
        1,
    );

    assert!(
        runtime
            .store
            .replace_pinned_tool_status_atomic(entry_id, b"running\n")
            .expect("replace status")
    );
    let rewritten = runtime.prepare_transcript_source(None).bytes;
    runtime.reconcile_transcript_commit_source_with_rewrite_mode(
        &rewritten,
        false,
        "pinned status replacement",
        TranscriptSourceRewriteMode::PreserveSameEpoch,
    );
    assert_eq!(
        runtime.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Stable
    );

    let source = runtime.prepare_transcript_source(None);
    let mut prepared = prepare_test_source_for_current_area(&runtime, &source);
    transcript_painter::stage_prepared_transcript_for_visual_offset(
        runtime.layout,
        &mut prepared,
        FrameRect { top: 1, bottom: 4 },
        2,
    )
    .expect("stage offset");
    let facts = runtime.plan_transcript_scroll(&prepared);
    assert!(facts.recovery_rebase);
    assert_eq!(facts.semantic_rows, 2);
    assert_eq!(facts.planned_rows, 2);
    commit_prepared_for_test(&mut runtime, &source, &mut prepared).expect("scroll transition");
    assert_eq!(
        runtime.transcript_commit_diagnostic().state,
        TranscriptCommitDiagnosticState::Stable
    );
    assert!(runtime.store.transcript_cache_origin_untrimmed);
    let next = runtime.prepare_transcript_source(None);
    assert!(runtime.stable_transcript_projection_for_flow(&next.bytes).is_some());
}

fn byte_occurrences(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .filter(|window| *window == needle)
        .count()
}
