use super::*;
use crate::source_preparation::prepare_indexed_full_transcript_window_source_interruptible;
use crate::transcript_blocks::TranscriptEntryClass;
use crate::transcript_store::retained_text_start;

fn with_provenance(
    mut source: TranscriptPreparationSource,
    provenance: &[LineProvenance],
) -> TranscriptPreparationSource {
    source.line_provenance = provenance.to_vec();
    source
}

#[test]
fn retention_rebase_uses_entry_identity_for_duplicate_content() {
    let before = with_provenance(
        prepare_indexed_full_transcript_window_source_interruptible::<fn() -> bool>(
            b"same\nsame\nsame\nsame".to_vec(),
            80,
            None,
        )
        .expect("source"),
        &[
            LineProvenance::Entry {
                entry_id: 1,
                entry_class: TranscriptEntryClass::UnknownRaw,
                projection_part: ProjectionPart::Body,
            },
            LineProvenance::Entry {
                entry_id: 2,
                entry_class: TranscriptEntryClass::UnknownRaw,
                projection_part: ProjectionPart::Body,
            },
            LineProvenance::Entry {
                entry_id: 3,
                entry_class: TranscriptEntryClass::UnknownRaw,
                projection_part: ProjectionPart::Body,
            },
            LineProvenance::Entry {
                entry_id: 4,
                entry_class: TranscriptEntryClass::UnknownRaw,
                projection_part: ProjectionPart::Body,
            },
        ],
    );
    let retained = with_provenance(
        prepare_indexed_full_transcript_window_source_interruptible::<fn() -> bool>(b"same\nsame".to_vec(), 80, None)
            .expect("source"),
        &before.line_provenance[2..],
    );
    let mapping = RetentionRebase::new(&before, &retained, &[]);
    for (offset, expected) in [(0, 0_u32), (1, 0), (2, 0), (3, 1), (4, 2)] {
        assert_eq!(mapping.visual(offset), expected);
        assert_eq!(mapping.line(offset as usize), expected as usize);
    }
    assert_eq!(mapping.byte(2), 0);
    assert_eq!(mapping.byte(12), 2);
    assert_eq!(mapping.byte(before.bytes.len()), retained.bytes.len());
}

#[test]
fn retention_rebase_saturates_offsets_inside_a_trimmed_raw_prefix() {
    let text = b"abcdefghij\nklmnop";
    let provenance = [
        LineProvenance::Entry {
            entry_id: 1,
            entry_class: TranscriptEntryClass::UnknownRaw,
            projection_part: ProjectionPart::Body,
        },
        LineProvenance::Entry {
            entry_id: 1,
            entry_class: TranscriptEntryClass::UnknownRaw,
            projection_part: ProjectionPart::Body,
        },
    ];
    let before = with_provenance(
        prepare_indexed_full_transcript_window_source_interruptible::<fn() -> bool>(text.to_vec(), 3, None)
            .expect("source"),
        &provenance,
    );
    let retained = with_provenance(
        prepare_indexed_full_transcript_window_source_interruptible::<fn() -> bool>(text[2..].to_vec(), 3, None)
            .expect("source"),
        &provenance,
    );
    let rows = [RetentionEntryRows {
        entry_id: 1,
        removed_bytes: 2,
        before: &[0, 11],
        retained: &[0, 9],
        raw_before: Some(text),
        raw_retained: &text[2..],
        assistant_before: None,
        assistant_retained: None,
    }];
    let mapping = RetentionRebase::new(&before, &retained, &rows);

    assert_eq!(mapping.visual(0), 0);
    assert_eq!(mapping.byte(0), 0);
    assert_eq!(mapping.byte(1), 0);
}

#[test]
fn retention_text_cuts_preserve_utf8_boundaries() {
    let text = "é界abc";
    for target in 0..=text.len() {
        let start = retained_text_start(text.as_bytes(), target);
        assert!(text.len() - start <= target);
        assert!(std::str::from_utf8(&text.as_bytes()[start..]).is_ok());
    }
    assert_eq!(retained_text_start(text.as_bytes(), 5), 5);
    assert_eq!(retained_text_start(b"abc\ndef", 5), 4);
}
