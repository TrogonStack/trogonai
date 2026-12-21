use super::*;
use crate::retention_rebase::RetentionIdentity;
use crate::source_preparation::prepare_indexed_full_transcript_window_source_interruptible;
use crate::transcript_blocks::{ProjectionPart, TranscriptEntryClass};

fn entry_line(id: u32) -> LineProvenance {
    LineProvenance::Entry {
        entry_id: id,
        entry_class: TranscriptEntryClass::UnknownRaw,
        projection_part: ProjectionPart::Body,
    }
}

#[test]
fn rewrite_publication_preserves_preceding_gaps_without_committing_a_new_separator() {
    let mut before =
        prepare_indexed_full_transcript_window_source_interruptible::<fn() -> bool>(b"live\n\nold".to_vec(), 80, None)
            .expect("before source");
    before.line_provenance = vec![entry_line(1), LineProvenance::BlockSeparator, entry_line(2)];
    let mut next =
        prepare_indexed_full_transcript_window_source_interruptible::<fn() -> bool>(b"live\n\nnew".to_vec(), 80, None)
            .expect("next source");
    next.line_provenance = vec![entry_line(1), LineProvenance::BlockSeparator, entry_line(3)];
    preserve_publication_entries::<fn() -> bool>(&before, &mut next, &[2], None, None).expect("preserve");
    assert_eq!(next.bytes, b"live\n\nold\n\nnew");
    assert_eq!(next.publication_owned_end, b"live\n\nold".len());
    let entries = [
        TranscriptEntry::RawBytes {
            id: 1,
            created_at_ms: 0,
            inline_hidden: false,
            bytes: b"live".to_vec(),
            class: RawEntryClass::ToolStatus,
            lifecycle_pinned: false,
        },
        TranscriptEntry::RawBytes {
            id: 3,
            created_at_ms: 0,
            inline_hidden: false,
            bytes: b"new".to_vec(),
            class: RawEntryClass::UnknownRaw,
            lifecycle_pinned: false,
        },
    ];
    let mut identity = RetentionIdentity::capture(&TestHost { entries: &entries }, &next);
    assert_eq!(identity.publication_release_floor, 4);
    let rows = retain_prefix(&mut identity, &entries, b"live\n\nold\n", 80);
    assert_eq!(rows, 3);
    assert_eq!(identity.publication_release_floor, 3);
    assert_eq!(identity.text_extents.len(), 1);
}

struct TestHost<'a> {
    entries: &'a [TranscriptEntry],
}

impl TranscriptPreparationState for TestHost<'_> {
    fn entries(&self) -> &[TranscriptEntry] {
        self.entries
    }
    fn tool_details(&self) -> &[crate::transcript_blocks::ToolDetailRecord] {
        &[]
    }
    fn command_output_blocks(&self) -> &[crate::command_output_runtime::CommandOutputBlock] {
        &[]
    }
    fn folded_command_blocks(&self) -> &[crate::command_output_runtime::FoldedCommandBlock] {
        &[]
    }
    fn transcript_bytes(&self) -> &[u8] {
        &[]
    }
    fn columns(&self) -> u16 {
        80
    }
    fn command_output_render_policy(&self) -> crate::command_output_runtime::CommandOutputRenderPolicy<'_> {
        crate::command_output_runtime::CommandOutputRenderPolicy::default()
    }
    fn presentation_mode(&self) -> crate::retired_settings::PresentationMode {
        crate::retired_settings::PresentationMode::Legacy
    }
}

use crate::source_preparation::TranscriptPreparationState;
