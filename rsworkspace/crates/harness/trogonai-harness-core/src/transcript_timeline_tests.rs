use trogonai_harness_render::transcript_blocks::RawEntryClass;

use super::*;

#[test]
fn transcript_timeline_filters_banners_and_masks_raw_entries() {
    let entries = vec![
        TranscriptEntry::RawBytes {
            id: 1,
            created_at_ms: 1_000,
            bytes: b"\x1b[31mvisible\x1b[0m PASSWORD=abcdefghijklmnop".to_vec(),
            class: RawEntryClass::UnknownRaw,
            lifecycle_pinned: false,
            inline_hidden: false,
        },
        TranscriptEntry::RawBytes {
            id: 2,
            created_at_ms: 2_000,
            bytes: "░░░".as_bytes().to_vec(),
            class: RawEntryClass::Welcome,
            lifecycle_pinned: false,
            inline_hidden: false,
        },
    ];
    let text = write_transcript_timeline(&entries);
    assert!(text.contains("[1970-01-01T00:00:01.000Z] raw"));
    assert!(text.contains("PASSWORD=[redacted]"));
    assert!(!text.contains("\x1b"));
    assert!(!text.contains('░'));
}
