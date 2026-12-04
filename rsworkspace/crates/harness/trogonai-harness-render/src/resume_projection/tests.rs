fn bytes_contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

use trogonai_harness_text::diff::{DIFF_BLOCK_START_PREFIX, FullDiff};
use trogonai_harness_types::chat::ToolCall;
use trogonai_harness_types::{
    Layout, NoticeTone, NoticeVisibility, TokenCount, ToolCallId, ToolLifecycleId, ToolName, TurnTokens,
};

use super::*;
use crate::transcript_blocks::{RawEntryClass, Styles};

fn fixture_layout(cols: u16, rows: u16) -> Layout {
    Layout::from_size(rows, cols, 4).expect("fixture layout")
}

fn resume_layout_80x40() -> Layout {
    fixture_layout(80, 40)
}

fn resume_layout_72x24() -> Layout {
    fixture_layout(72, 24)
}

#[test]
fn finalizes_complete_flow_before_one_retained_tail_pass() {
    let mut source = TranscriptRuntime {
        layout: resume_layout_80x40(),
        store: TranscriptStore::default(),
        ..TranscriptRuntime::default()
    };
    source.store.max_retained_transcript_bytes = 96;
    let mut projection = ResumeProjection::init(&source, 42, 1);
    projection
        .append_notice(SemanticNotice {
            topic: "session".to_owned(),
            tone: NoticeTone::Neutral,
            body: "resumed: fixture".to_owned(),
            visibility: NoticeVisibility::CompactAndFull,
        })
        .expect("notice");
    for index in 0..12 {
        let line = format!("historical marker {index}\n");
        projection
            .append_raw_classified(line.as_bytes(), RawEntryClass::UnknownRaw)
            .expect("marker");
    }
    projection.finalize().expect("finalize");

    let publication = projection.publication_source().expect("publication source");
    assert!(bytes_contains(&publication.bytes, b"historical marker 0"));
    assert!(bytes_contains(&publication.bytes, b"historical marker 11"));
    assert!(projection.runtime().entries().len() < 13);
}

#[test]
fn empty_resume_projection_keeps_presentation_policy_without_source_conversation() {
    let mut source = TranscriptRuntime {
        layout: resume_layout_72x24(),
        store: TranscriptStore {
            ..TranscriptStore::default()
        },
        ..TranscriptRuntime::default()
    };
    source.append_raw_transcript_entry(b"main-only marker\n");

    let mut projection = ResumeProjection::init_empty(&source, 42, 1);
    assert_eq!(
        source.store.presentation_mode,
        projection.runtime().store.presentation_mode
    );
    assert_eq!(source.layout.cols(), projection.runtime().layout.cols());
    assert_eq!(projection.runtime().entries().len(), 0);
    assert!(projection.runtime().store.transcript.is_empty());

    projection
        .append_raw_classified(b"child-only marker\n", RawEntryClass::UnknownRaw)
        .expect("child marker");
    projection.finalize().expect("finalize");
    let publication = projection.publication_source().expect("publication source");
    assert!(!bytes_contains(&publication.bytes, b"main-only marker"));
    assert!(bytes_contains(&publication.bytes, b"child-only marker"));
    assert_eq!(source.entries().len(), 1);
}

#[test]
fn installs_complete_publication_and_retained_continuation_together() {
    let mut source = TranscriptRuntime {
        layout: resume_layout_80x40(),
        store: TranscriptStore::default(),
        ..TranscriptRuntime::default()
    };
    source.store.max_retained_transcript_bytes = 96;

    let mut target = TranscriptRuntime {
        layout: source.layout,
        store: TranscriptStore {
            max_retained_transcript_bytes: source.store.max_retained_transcript_bytes,
            ..TranscriptStore::default()
        },
        ..TranscriptRuntime::default()
    };

    let mut projection = ResumeProjection::init(&source, 42, 1);
    for index in 0..12 {
        let line = format!("publication marker {index}\n");
        projection
            .append_raw_classified(line.as_bytes(), RawEntryClass::UnknownRaw)
            .expect("marker");
    }
    projection.finalize().expect("finalize");
    projection.install(&mut target);

    assert!(bytes_contains(target.pending_resume_flow(), b"publication marker 0"));
    assert!(bytes_contains(target.pending_resume_flow(), b"publication marker 11"));
    assert!(target.entries().len() < 12);
    let prepared = target.prepare_transcript_source(None);
    assert_eq!(target.pending_resume_flow(), prepared.bytes.as_slice());
}

#[test]
fn transfers_a_complete_standalone_runtime() {
    let source = TranscriptRuntime {
        layout: resume_layout_72x24(),
        store: TranscriptStore::default(),
        ..TranscriptRuntime::default()
    };

    let mut projection = ResumeProjection::init_empty(&source, 42, 1);
    projection
        .append_assistant_text("standalone child\n")
        .expect("assistant");
    projection.finalize().expect("finalize");

    let runtime = projection.into_runtime();
    assert_eq!(source.layout.cols(), runtime.layout.cols());
    assert!(bytes_contains(runtime.pending_resume_flow(), b"standalone child"));
}

#[test]
fn transfers_standalone_full_diff_sidecars() {
    let source = TranscriptRuntime {
        layout: fixture_layout(72, 24),
        store: TranscriptStore::default(),
        ..TranscriptRuntime::default()
    };

    let mut projection = ResumeProjection::init_empty(&source, 42, 7);
    let payload = DiffEntryPayload {
        preview: b"preview\n".to_vec(),
        additions: 0,
        deletions: 0,
        full: Some(FullDiff::new(
            b"complete diff\n".to_vec(),
            ToolLifecycleId::new(
                trogonai_harness_types::TurnId::new(3),
                ToolCallId::new("diff-call").expect("call id"),
            ),
        )),
    };
    projection.append_diff(payload).expect("diff");
    projection.finalize().expect("finalize");

    let pending = projection.take_pending_diffs();
    let runtime = projection.into_runtime();

    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, DiffBlockId::new(7));
    assert_eq!(
        pending[0].full.as_ref().expect("full diff").content(),
        b"complete diff\n"
    );
    assert!(runtime.pending_resume_flow().starts_with(DIFF_BLOCK_START_PREFIX));
}

#[test]
fn uses_explicit_timestamp_for_command_output() {
    let source = TranscriptRuntime {
        layout: fixture_layout(80, 24),
        store: TranscriptStore::default(),
        ..TranscriptRuntime::default()
    };

    let mut projection = ResumeProjection::init(&source, 42, 1);
    projection
        .append_command_output(None, Stream::Stdout, "one\ntwo\n")
        .expect("output");
    projection.finish_command_output(None).expect("finish");

    let command_entries = projection
        .runtime()
        .entries()
        .iter()
        .filter(|entry| {
            matches!(
                entry,
                TranscriptEntry::RawBytes {
                    inline_hidden: false,
                    class: RawEntryClass::CommandOutput,
                    ..
                }
            )
        })
        .count();
    assert!(command_entries > 0);
    assert!(projection.runtime().entries().iter().any(|entry| {
        matches!(
            entry,
            TranscriptEntry::RawBytes {
                inline_hidden: false,
                created_at_ms: 42,
                class: RawEntryClass::CommandOutput,
                ..
            }
        )
    }));
}

#[test]
fn live_resume_projection_preserves_an_incomplete_command_block() {
    let source = TranscriptRuntime {
        layout: fixture_layout(80, 24),
        store: TranscriptStore {
            ..TranscriptStore::default()
        },
        ..TranscriptRuntime::default()
    };
    let lifecycle_id = ToolLifecycleId::new(
        trogonai_harness_types::TurnId::new(7),
        ToolCallId::new("streaming-command").expect("call id"),
    );

    let mut projection = ResumeProjection::init_empty(&source, 42, 1);
    projection
        .append_command_output(Some(&lifecycle_id), Stream::Stdout, "partial output\n")
        .expect("output");
    projection.finalize_live_presentation().expect("finalize live");
    assert!(
        projection
            .runtime()
            .store
            .command
            .command_output_display
            .open_command_block
            .is_some()
    );
    assert!(
        projection
            .publication_source()
            .expect("publication")
            .bytes
            .windows(14)
            .any(|window| window == b"partial output")
    );

    let mut runtime = projection.into_runtime();
    let styles = Styles::default();
    command_output_runtime::write_command_output_chunk_detached(
        &mut runtime.store.command,
        styles,
        Some(&lifecycle_id),
        Stream::Stdout,
        b"completed output\n",
        true,
        43,
    )
    .expect("chunk");
    command_output_runtime::flush_command_output_summary_detached(
        &mut runtime.store.command,
        Styles::default(),
        Some(&lifecycle_id),
        44,
    )
    .expect("flush");
    assert!(
        runtime
            .store
            .command
            .command_output_display
            .open_command_block
            .is_none()
    );
}

#[test]
fn set_created_at_ms_ignores_non_positive_values() {
    let source = TranscriptRuntime {
        layout: resume_layout_72x24(),
        store: TranscriptStore::default(),
        ..TranscriptRuntime::default()
    };
    let mut projection = ResumeProjection::init_empty(&source, 42, 1);
    projection.set_created_at_ms(0);
    let first = projection
        .append_raw_classified(b"first\n", RawEntryClass::UnknownRaw)
        .expect("first");
    projection.set_created_at_ms(99);
    let second = projection
        .append_raw_classified(b"second\n", RawEntryClass::UnknownRaw)
        .expect("second");
    assert!(matches!(
        projection.runtime().entries().iter().find(|entry| entry.id() == first),
        Some(TranscriptEntry::RawBytes {
            inline_hidden: false,
            created_at_ms: 42,
            ..
        })
    ));
    assert!(matches!(
        projection.runtime().entries().iter().find(|entry| entry.id() == second),
        Some(TranscriptEntry::RawBytes {
            inline_hidden: false,
            created_at_ms: 99,
            ..
        })
    ));
}

#[test]
fn append_turn_summary_stamps_the_projection_runtime() {
    let source = TranscriptRuntime {
        layout: resume_layout_72x24(),
        store: TranscriptStore::default(),
        ..TranscriptRuntime::default()
    };
    let mut projection = ResumeProjection::init_empty(&source, 42, 1);
    projection
        .append_turn_summary(&TurnSummary {
            duration: std::time::Duration::from_millis(1_500),
            tokens: TurnTokens {
                input: TokenCount::Exact(12),
                output: TokenCount::Exact(34),
            },
            ..TurnSummary::default()
        })
        .expect("summary");
    assert!(projection.runtime().entries().iter().any(|entry| {
        matches!(
            entry,
            TranscriptEntry::RawBytes {
                inline_hidden: false,
                class: RawEntryClass::TurnSummary,
                ..
            }
        )
    }));
}

#[test]
fn set_historical_tool_command_metadata_updates_retained_detail() {
    let source = TranscriptRuntime {
        layout: resume_layout_72x24(),
        store: TranscriptStore::default(),
        ..TranscriptRuntime::default()
    };
    let mut projection = ResumeProjection::init_empty(&source, 42, 1);
    let entry_id = projection
        .append_tool_status(ToolOutcomeKind::Completed, "done")
        .expect("status");
    projection
        .attach_historical_tool_call_without_result(
            entry_id,
            &ToolCall::local(
                ToolCallId::new("metadata-call").expect("call id"),
                ToolName::new("shell.run").expect("tool name"),
                r#"{"command":"npm install"}"#.to_owned(),
            ),
        )
        .expect("detail");
    projection
        .set_historical_tool_command_metadata(entry_id, "npm install", "Installed package")
        .expect("metadata");
    let detail = projection
        .runtime()
        .store
        .command
        .tool_details
        .iter()
        .find(|detail| detail.entry_id == entry_id)
        .expect("detail");
    assert_eq!(detail.command_display.as_deref(), Some("npm install"));
    assert_eq!(detail.command_action_label.as_deref(), Some("Installed package"));
}
