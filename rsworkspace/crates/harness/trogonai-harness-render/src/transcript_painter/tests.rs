use super::*;
use crate::viewport_selection::{build_hard_line_starts, hard_line_ref_at, visible_from_transcript};
use trogonai_harness_terminal::engine::FeedStats;

fn batch(bytes: &[u8], cols: u16) -> (Vec<VisibleTranscriptLine<'static>>, Vec<u16>) {
    let starts = build_hard_line_starts(bytes);
    let mut lines = Vec::new();
    let mut rows = Vec::new();
    for index in 0..starts.len() {
        let line_ref = hard_line_ref_at(&starts, bytes.len(), index);
        rows.push(visual_rows_for_line(line_ref.resolve(bytes), cols));
        lines.push(visible_from_transcript(line_ref));
    }
    (lines, rows)
}

fn paint_context(cols: u16, rows: u16) -> TranscriptPaintContext {
    TranscriptPaintContext {
        layout: Layout::from_geometry(rows, cols, rows, rows, rows, rows, rows),
        replaceable_last_line: false,
        replaceable_start: 0,
        replaceable_row: 1,
    }
}

#[test]
fn document_append_preparation_emits_terminal_ready_newlines() {
    assert_eq!(
        prepare_transcript_document_append_bytes(b"one\ntwo\n", 80, 0, 8, false).expect("valid append"),
        b"one\r\ntwo\r\n"
    );
    assert_eq!(
        prepare_transcript_document_append_bytes(b"no newline", 80, 0, 10, false).expect("valid append"),
        b""
    );
}

#[test]
fn document_append_reports_a_pending_wrap_at_its_start_boundary() {
    let raw = b"\x1b[31m\x1b]8;;https://example.com\x1b\\12345678X\nY\n";
    let start = raw.len() - b"X\nY\n".len();
    let prepared = prepare_transcript_document_append(raw, 8, start, raw.len(), true).expect("valid append");

    assert!(prepared.start_pending_wrap);
    assert!(
        prepared
            .bytes
            .windows(b"X\r\nY\r\n".len())
            .any(|window| window == b"X\r\nY\r\n")
    );
}

#[test]
fn document_append_preparation_preserves_presentation_boundaries() {
    let open = b"\x1b]8;id=trogonai-42;https://example.com\x1b\\";
    let raw = b"old\nnew";
    let close = b"\x1b]8;;\x1b\\";
    let mut source = open.to_vec();
    source.extend_from_slice(raw);
    source.extend_from_slice(close);
    let prepared = prepare_transcript_document_append_bytes(&source, 80, open.len(), open.len() + raw.len(), true)
        .expect("valid append");
    let mut expected = open.to_vec();
    expected.extend_from_slice(b"old\r\nnew");
    expected.extend_from_slice(close);
    assert_eq!(prepared, expected);
}

#[test]
fn measured_history_endpoint_advances_through_exact_wrapped_rows() {
    let bytes = b"abcdefghij\nklmnopqrst\nuvwxyz";
    let (lines, _) = batch(bytes, 10);
    let visible = VisibleTranscriptBatch {
        transcript: TranscriptBuffer { bytes },
        lines: &lines,
    };
    let endpoint = advance_measured_history_endpoint(
        visible,
        ViewportSelection {
            top_row: 1,
            bottom_row: 3,
            start_line: 0,
            partial_skip_rows: 0,
            line_count: lines.len(),
            last_visible_row: 0,
            last_visible_row_blank: false,
            tail_kind: None,
            replaceable_start_row: 0,
            split_active: false,
            split_prefix_lines: 0,
            split_suffix_start_line: 0,
        },
        10,
        5,
        1,
    )
    .expect("measured endpoint");
    assert_eq!(endpoint.flow_offset, 5);
}

#[test]
fn committed_measured_endpoint_advances_by_source_hard_row_groups() {
    let flow = b"aaaaaaaaaaaaaaaaaaaaa\nbbbbbbbbbbbbbbbbbbbbb\n";
    let advanced = advance_measured_history_origin_for_committed_rows(
        flow,
        Some(MeasuredHistoryOrigin {
            source_cols: 10,
            source_visual_offset: 0,
            endpoint: Some(MeasuredHistoryEndpoint {
                span_start_flow_offset: 0,
                flow_offset: 0,
                hard_row_cols: 10,
            }),
        }),
        6,
        5,
    )
    .expect("origin");
    assert_eq!(advanced.endpoint.expect("endpoint").flow_offset, 22);
}

#[test]
fn resize_history_offset_preserves_the_measured_intra_line_endpoint() {
    let rows = [1, 1, 2, 1];
    let mut selection = ViewportSelection {
        top_row: 1,
        bottom_row: 8,
        start_line: 0,
        partial_skip_rows: 0,
        line_count: rows.len(),
        last_visible_row: 0,
        last_visible_row_blank: false,
        tail_kind: None,
        replaceable_start_row: 0,
        split_active: false,
        split_prefix_lines: 0,
        split_suffix_start_line: 0,
    };
    assert!(apply_resize_history_offset(&mut selection, &rows, 3));
    assert_eq!(selection.start_line, 2);
    assert_eq!(selection.partial_skip_rows, 1);
}

#[test]
fn measured_source_rows_reject_a_folded_boundary() {
    let bytes = b"abcdefghij\nhidden";
    let (mut lines, _) = batch(bytes, 5);
    lines[1] = VisibleTranscriptLine::FoldedLine {
        text: b"folded",
        stream: CommandOutputStream::Stdout,
    };
    assert!(
        collect_measured_source_rows(
            VisibleTranscriptBatch {
                transcript: TranscriptBuffer { bytes },
                lines: &lines,
            },
            5,
            0,
            bytes.len(),
        )
        .is_none()
    );
}

#[test]
fn rewinding_a_measured_endpoint_returns_to_the_advance_origin() {
    let bytes = b"abcdefghij\nklmnopqrst\nuvwxyz";
    let (lines, _) = batch(bytes, 10);
    let visible = VisibleTranscriptBatch {
        transcript: TranscriptBuffer { bytes },
        lines: &lines,
    };
    let endpoint = advance_measured_history_endpoint(
        visible,
        ViewportSelection {
            top_row: 1,
            bottom_row: 3,
            start_line: 0,
            partial_skip_rows: 0,
            line_count: lines.len(),
            last_visible_row: 0,
            last_visible_row_blank: false,
            tail_kind: None,
            replaceable_start_row: 0,
            split_active: false,
            split_prefix_lines: 0,
            split_suffix_start_line: 0,
        },
        10,
        5,
        3,
    )
    .expect("measured endpoint");
    assert_eq!(endpoint.flow_offset, 16);
    assert_eq!(
        rewind_measured_history_endpoint(visible, endpoint, 5, 3),
        Some(endpoint.span_start_flow_offset)
    );
    assert_eq!(rewind_measured_history_endpoint(visible, endpoint, 5, 1), Some(11));
}

#[test]
fn empty_hard_line_start_maps_to_its_exact_visual_row() {
    let bytes = b"head\n\ntail";
    let (lines, rows) = batch(bytes, 10);
    let visible = VisibleTranscriptBatch {
        transcript: TranscriptBuffer { bytes },
        lines: &lines,
    };
    let projection = visual_projection_for_flow_offset(visible, &rows, 10, 5).expect("projection");
    assert_eq!(projection.visual_offset, 1);
    assert!(projection.exact);
    assert_eq!(visual_offset_for_exact_flow_offset(visible, &rows, 10, 5), Some(1));
}

#[test]
fn resize_history_offset_replays_the_welcome_tail_when_history_returns() {
    let rows = [1, 1, 1, 1, 2, 1, 1, 2];
    let boundary = LeadingWelcomeBoundary {
        full_cut_line: 7,
        tail_replay_line: 5,
    };
    assert_eq!(preserve_welcome_replay_boundary(4, 4, Some(boundary), &rows), 8);
    assert_eq!(preserve_welcome_replay_boundary(4, -2, Some(boundary), &rows), 6);
}

#[test]
fn resize_history_offset_drops_a_pinned_welcome_split() {
    let rows = [1, 1, 1, 1, 1];
    let mut selection = ViewportSelection {
        top_row: 1,
        bottom_row: 4,
        start_line: 0,
        partial_skip_rows: 0,
        line_count: 4,
        last_visible_row: 0,
        last_visible_row_blank: false,
        tail_kind: None,
        replaceable_start_row: 0,
        split_active: true,
        split_prefix_lines: 2,
        split_suffix_start_line: 3,
    };
    let _ = apply_resize_history_offset(&mut selection, &rows, 2);
    assert!(!selection.split_active);
    assert_eq!(selection.start_line, 3);
}

#[test]
fn reset_replay_document_preserves_folded_rows_without_filler() {
    let bytes = b"hidden raw source\ntail";
    let (mut lines, mut rows) = batch(bytes, 24);
    lines[0] = VisibleTranscriptLine::FoldedLine {
        text: b"folded-prefix",
        stream: CommandOutputStream::Stdout,
    };
    rows[0] = 1;
    let replay = prepare_reset_replay_document(paint_context(24, 8), bytes, &lines, &rows, false, 0).expect("replay");
    assert!(
        replay
            .windows(b"folded-prefix".len())
            .any(|window| window == b"folded-prefix")
    );
    assert!(replay.windows(4).any(|window| window == b"tail"));
    assert_eq!(replay.windows(2).filter(|window| *window == b"\r\n").count(), 1);
    let mut terminal = Grid::new(24, 1).expect("grid");
    let mut stats = FeedStats::default();
    terminal.feed_with_stats(&replay, &mut stats).expect("feed replay");
    assert_eq!(stats.scroll_rows, 1);
}

#[test]
fn reset_replay_document_fills_unused_tail_without_scrolling_blanks() {
    let bytes = b"head\ntail";
    let (lines, rows) = batch(bytes, 10);
    let replay = prepare_reset_replay_document(paint_context(10, 8), bytes, &lines, &rows, false, 2).expect("replay");
    let mut terminal = Grid::new(10, 4).expect("grid");
    let mut stats = FeedStats::default();
    terminal.feed_with_stats(&replay, &mut stats).expect("feed replay");
    assert_eq!(stats.scroll_rows, 0);
    let mut row = String::new();
    terminal.row_text_trimmed(1, &mut row);
    assert_eq!(row, "head");
    row.clear();
    terminal.row_text_trimmed(2, &mut row);
    assert_eq!(row, "tail");
}

#[test]
fn reset_replay_document_crosses_the_u16_row_chunk_boundary() {
    let mut bytes = vec![b'x'; usize::from(u16::MAX)];
    bytes.extend_from_slice(b"\ntail");
    let (lines, rows) = batch(&bytes, 1);
    assert_eq!(total_visual_rows(&rows), u32::from(u16::MAX) + 4);
    let replay = prepare_reset_replay_document(paint_context(1, 8), &bytes, &lines, &rows, false, 0).expect("replay");
    assert!(replay.windows(4).any(|window| window == b"tail"));
}
