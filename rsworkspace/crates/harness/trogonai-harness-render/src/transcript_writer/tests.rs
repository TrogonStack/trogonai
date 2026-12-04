use crate::transcript_blocks::TranscriptEntry;

use super::*;

fn layout() -> Layout {
    Layout::from_geometry(10, 80, 7, 8, 9, 10, 10)
}

#[test]
fn recorded_raw_write_updates_cache_entry_and_cursor() {
    let mut writer = TranscriptWriter::new(TranscriptStore::default(), layout());

    let entry_id = writer.write_transcript(b"banner line\n", true);

    assert_eq!(entry_id, 1);
    assert_eq!(writer.store.transcript, b"banner line\n");
    assert!(matches!(
        &writer.store.command.entries[..],
        [TranscriptEntry::RawBytes {
            id: 1,
            inline_hidden: false,
            bytes,
            class: RawEntryClass::UnknownRaw,
            ..
        }] if bytes == b"banner line\n"
    ));
    assert_eq!(writer.store.cursor_row, 2);
    assert_eq!(writer.store.cursor_col, 1);
}

#[test]
fn classified_write_keeps_the_raw_entry_class() {
    let mut writer = TranscriptWriter::new(TranscriptStore::default(), layout());

    writer.write_transcript_classified(b"cancelled\n", true, RawEntryClass::QuestionResolution);

    assert!(matches!(
        &writer.store.command.entries[..],
        [TranscriptEntry::RawBytes {
            inline_hidden: false,
            class: RawEntryClass::QuestionResolution,
            ..
        }]
    ));
}

#[test]
fn cache_bytes_do_not_create_a_retained_entry() {
    let mut writer = TranscriptWriter::new(TranscriptStore::default(), layout());

    writer.write_transcript_bytes(b"structured writer bytes\n", true);

    assert!(writer.store.command.entries.is_empty());
    assert_eq!(writer.store.transcript, b"structured writer bytes\n");
    assert_eq!(writer.store.paint_request, TranscriptPaintRequest::All);
}

#[test]
fn cache_only_bytes_advance_cursor_without_mutating_the_cache() {
    let mut store = TranscriptStore::default();
    store.transcript.extend_from_slice(b"stable\n");
    let mut writer = TranscriptWriter::new(store, layout());

    writer.write_transcript(b"transient only\n", false);

    assert_eq!(writer.store.transcript, b"stable\n");
    assert!(writer.store.command.entries.is_empty());
    assert_eq!(writer.store.cursor_row, 2);
    assert!(writer.transcript_band_dirty);
}

#[test]
fn non_default_layout_width_drives_cursor_and_source_preparation() {
    let narrow = Layout::from_geometry(10, 40, 7, 8, 9, 10, 10);
    let mut writer = TranscriptWriter::new(TranscriptStore::default(), narrow);

    writer.write_transcript(b"12345678901234567890123456789012345678901", true);

    let mut source = crate::source_preparation::prepare_transcript_source(&writer.store, None);
    source.ensure_line_index();
    assert_eq!(writer.store.cursor_row, 2);
    assert_eq!(source.columns, 40);
    assert_eq!(source.transcript_line_visual_rows, [2]);
}

#[test]
fn overflowing_write_defers_scroll_and_clamps_the_cursor() {
    let mut store = TranscriptStore {
        cursor_row: 5,
        owned_top_row: 5,
        ..TranscriptStore::default()
    };
    store.cursor_col = 1;
    let mut writer = TranscriptWriter::new(store, layout());
    writer.viewport_top_row = 5;
    writer.has_painted_transcript = true;

    writer.write_transcript(b"a\nb\nc\nd\ne\nf\ng\nh\n", true);

    assert_eq!(writer.viewport_top_row, 5);
    assert_eq!(writer.store.owned_top_row, 5);
    assert_eq!(writer.store.cursor_row, 7);
}

#[test]
fn visual_cursor_tracking_is_chunk_independent() {
    let narrow = Layout::from_geometry(40, 80, 35, 36, 37, 38, 39);
    let mut single = TranscriptWriter::new(TranscriptStore::default(), narrow);
    single.store.cursor_row = 35;
    let mut split = single.clone();
    let full = vec![b'X'; 2_000];
    let half = vec![b'X'; 1_000];

    single.write_transcript_bytes(&full, true);
    split.write_transcript_bytes(&half, true);
    split.write_transcript_bytes(&half, true);

    assert_eq!(single.store.cursor_row, split.store.cursor_row);
    assert_eq!(single.store.cursor_col, split.store.cursor_col);
    assert_eq!(single.viewport_top_row, split.viewport_top_row);
}

#[test]
fn reconstructive_paint_replaces_a_poisoned_cache() {
    let mut store = TranscriptStore::default();
    store.append_raw_bytes_entry_classified(b"recorded reconstruction\n", RawEntryClass::SubagentStatus);
    store.transcript.extend_from_slice(b"poisoned cache\n");
    let mut writer = TranscriptWriter::new(store, layout());

    writer.reconstructive_paint();

    assert!(writer.store.transcript.windows(8).any(|part| part == b"recorded"));
    assert!(!writer.store.transcript.windows(8).any(|part| part == b"poisoned"));
    assert!(writer.viewport_clear_pending);
    assert!(writer.transcript_band_dirty);
    assert_eq!(
        writer.frame_invalidations.ranges(),
        &[FrameInvalidationRange {
            reason: FrameInvalidationReason::DiagnosticWipe,
            top: 1,
            bottom: 10,
        }]
    );
}
