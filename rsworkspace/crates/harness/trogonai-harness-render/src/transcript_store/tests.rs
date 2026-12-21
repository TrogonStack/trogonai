use trogonai_harness_types::{NoticeTone, NoticeVisibility};

use super::*;

#[test]
fn capped_append_keeps_latest_complete_line() {
    let mut bytes = b"a\nb\nc\n".to_vec();
    append_capped_within_capacity(&mut bytes, b"", 4, &mut false, &mut 0);
    assert_eq!(bytes, b"c\n");
}

#[test]
fn capped_append_keeps_suffix_when_no_newline_exists() {
    let mut bytes = b"abcdefghij".to_vec();
    append_capped_within_capacity(&mut bytes, b"", 5, &mut false, &mut 0);
    assert_eq!(bytes, b"fghij");
}

#[test]
fn zero_limit_drops_the_complete_source() {
    assert_eq!(capped_tail_start(b"abc", 0), 3);
    assert_eq!(capped_tail_start(b"", 0), 0);
    assert_eq!(capped_tail_start(b"0123456789", 0), 10);
}

#[test]
fn oversized_newline_tail_may_retain_less_than_the_cap() {
    let cap = 64;
    let mut oversized = vec![b'z'; cap + 16];
    let raw_cut = oversized.len() - cap;
    oversized[raw_cut + 7] = b'\n';
    let mut bytes = Vec::new();
    let appended = append_capped_within_capacity(&mut bytes, &oversized, cap, &mut false, &mut 0);
    assert_eq!(appended, oversized.len() - raw_cut - 8);
    assert!(bytes.len() < cap);
}

#[test]
fn semantic_notice_replacement_requires_the_producer_pin() {
    let mut store = TranscriptStore::default();
    let notice = SemanticNotice {
        topic: "build".into(),
        tone: NoticeTone::Information,
        body: "starting".into(),
        visibility: NoticeVisibility::CompactAndFull,
    };
    let id = store.append_semantic_notice_atomic(notice.clone());
    assert_eq!(
        store.replace_semantic_notice_atomic(id, notice),
        Err(TranscriptStoreError::MissingNoticeReplacementPin)
    );
}

#[test]
fn clearing_transcript_drops_tool_details_and_command_output_dirty_state() {
    let mut store = TranscriptStore::default();
    store.append_raw_transcript_entry(b"stale transcript\n");
    store.command.tool_details.push(ToolDetailRecord {
        entry_id: 1,
        created_at_ms: 0,
        tool_name: "tool".into(),
        captured_command: false,
        activity_kind: None,
        arguments_json: None,
        result: None,
        result_handle: None,
        command_artifact_handle: None,
        command_output_replay: None,
        command_process_presentation: None,
        command_display: None,
        command_action_label: None,
        outcome: None,
        fallback_disposition: None,
        lifecycle_id: None,
        presentation_group_id: None,
        command_output_entry_id: None,
    });
    store.command.dirty_entry_id = Some(1);
    store.command.transcript_dirty = true;

    store.clear_transcript();

    assert!(store.command.entries.is_empty());
    assert!(store.command.tool_details.is_empty());
    assert_eq!(store.command.dirty_entry_id, None);
    assert!(!store.command.transcript_dirty);
}

#[test]
fn entry_prefix_identity_rejects_retention_and_reposition() {
    let raw = |id| TranscriptEntry::RawBytes {
        id,
        inline_hidden: false,
        created_at_ms: 0,
        bytes: Vec::new(),
        class: RawEntryClass::UnknownRaw,
        lifecycle_pinned: false,
    };
    let previous = [raw(1), raw(2)];
    let appended = vec![raw(1), raw(2), raw(3)];
    let retained = vec![raw(2)];
    let repositioned = vec![raw(2), raw(1)];
    let previous_ids: Vec<u32> = previous.iter().map(TranscriptEntry::id).collect();
    assert!(entry_id_prefix_preserved(&previous_ids, &appended));
    assert!(!entry_id_prefix_preserved(&previous_ids, &retained));
    assert!(!entry_id_prefix_preserved(&previous_ids, &repositioned));
}

#[test]
fn replacing_a_pinned_status_preserves_its_identity() {
    let mut store = TranscriptStore::default();
    let id = store.append_pinned_tool_status_atomic(b"running\n");
    assert_eq!(store.replace_pinned_tool_status_atomic(id, b"finished\n"), Ok(true));
    assert_eq!(store.tool_status_entry_label(id), Some(b"finished".as_slice()));
    assert!(store.is_lifecycle_pinned(id));
}

fn custom_variant(light: bool) -> Theme {
    let mut theme = trogonai_harness_text::theme::builtin(light);
    theme.name = if light { "ocean-light" } else { "ocean-dark" }.into();
    if light {
        theme.inline_code_open = "\x1b[38;2;10;20;30m".into();
        theme.tag_style = "\x1b[4m".into();
        theme.selected_completion_style = "\x1b[7m".into();
    } else {
        theme.inline_code_open = "\x1b[38;2;200;100;50m".into();
        theme.tag_style = "\x1b[1m".into();
        theme.selected_completion_style = "\x1b[1m\x1b[38;5;100m".into();
    }
    theme
}

#[test]
fn a_custom_theme_flip_retints_owned_entries_with_its_own_escapes() {
    let mut store = TranscriptStore::default();
    let status = store.append_raw_bytes_entry_classified(
        b"\x1b[1m\x1b[38;5;100mpick\x1b[0m \x1b[1mtag\x1b[0m",
        RawEntryClass::ToolStatus,
    );
    let output = store.append_raw_bytes_entry_classified(b"\x1b[38;2;200;100;50moutput", RawEntryClass::CommandOutput);
    let assistant = store.append_assistant_turn_entry();
    store
        .lookup_assistant_segments(assistant)
        .expect("assistant")
        .text
        .extend_from_slice(b"\x1b[38;2;200;100;50mcode\x1b[39m");

    assert!(store.retint_entries_for_theme(&custom_variant(false), &custom_variant(true)));

    let bytes_of = |index: usize| match &store.command.entries[index] {
        TranscriptEntry::RawBytes { bytes, .. } => bytes.clone(),
        TranscriptEntry::AssistantTurn { segments, .. } => segments.text.clone(),
        other => panic!("unexpected entry {other:?}"),
    };
    assert_eq!(
        store
            .command
            .entries
            .iter()
            .map(TranscriptEntry::id)
            .collect::<Vec<_>>(),
        vec![status, output, assistant]
    );
    assert_eq!(bytes_of(0), b"\x1b[7mpick\x1b[0m \x1b[4mtag\x1b[0m");
    assert_eq!(bytes_of(1), b"\x1b[38;2;200;100;50moutput");
    assert_eq!(bytes_of(2), b"\x1b[38;2;10;20;30mcode\x1b[39m");
}

#[test]
fn a_flip_between_identical_escapes_leaves_the_store_untouched() {
    let mut store = TranscriptStore::default();
    store.append_raw_bytes_entry_classified(b"\x1b[38;5;255mstatus", RawEntryClass::ToolStatus);
    let mut light_twin = Theme::trogonai_dark();
    light_twin.name = "twin-light".into();
    light_twin.light = true;

    assert!(!store.retint_entries_for_theme(&Theme::trogonai_dark(), &light_twin));
    assert!(matches!(
        &store.command.entries[0],
        TranscriptEntry::RawBytes { bytes, .. } if bytes == b"\x1b[38;5;255mstatus"
    ));
}

#[test]
fn theme_retint_skips_command_output_owned_colors() {
    let mut store = TranscriptStore::default();
    let status = store.append_raw_bytes_entry_classified(b"\x1b[38;5;255mstatus", RawEntryClass::ToolStatus);
    let output = store.append_raw_bytes_entry_classified(b"\x1b[38;5;255moutput", RawEntryClass::CommandOutput);
    assert!(store.retint_entries_for_theme(&Theme::trogonai_dark(), &Theme::trogonai_light()));
    assert_eq!(
        store.command.entries[0],
        TranscriptEntry::RawBytes {
            id: status,
            inline_hidden: false,
            created_at_ms: 0,
            bytes: b"\x1b[38;5;235mstatus".to_vec(),
            class: RawEntryClass::ToolStatus,
            lifecycle_pinned: false,
        }
    );
    assert_eq!(store.command.entries[1].id(), output);
    assert!(matches!(
        &store.command.entries[1],
        TranscriptEntry::RawBytes { bytes, .. } if bytes == b"\x1b[38;5;255moutput"
    ));
}

fn full_retention_passes_while_streaming(mut store: TranscriptStore, entries: usize, chunks: usize) -> usize {
    for index in 0..entries {
        store.append_raw_transcript_entry_classified(
            format!("listing-row-{index}\n").as_bytes(),
            RawEntryClass::CommandOutput,
        );
    }
    let before = FULL_RETENTION_PASSES.with(std::cell::Cell::get);
    for _ in 0..chunks {
        store.stream_assistant_chunk(b"streamed reply text ");
    }
    FULL_RETENTION_PASSES.with(std::cell::Cell::get) - before
}

#[test]
fn a_streamed_chunk_does_no_work_proportional_to_transcript_size() {
    assert_streaming_runs_at_most_one_retention_pass(TranscriptStore::default);
}

#[test]
fn a_streamed_chunk_under_a_finite_cap_does_no_work_proportional_to_transcript_size() {
    // A finite cap adds a byte-total check to every append; it must not
    // turn idle appends into full passes. The check's own cost is guarded
    // by the `transcript` bench, which runs under the same cap.
    assert_streaming_runs_at_most_one_retention_pass(|| TranscriptStore::new(4 << 20, 4 << 20));
}

fn assert_streaming_runs_at_most_one_retention_pass(store: impl Fn() -> TranscriptStore) {
    let small = full_retention_passes_while_streaming(store(), 100, 200);
    let large = full_retention_passes_while_streaming(store(), 3_000, 200);
    assert_eq!(small, large, "streaming cost must not depend on transcript size");
    assert!(
        large <= 1,
        "200 streamed chunks ran {large} full retention passes; only the first append \
             after the transcript settles may run one"
    );
}

#[test]
fn streaming_past_a_finite_cap_runs_a_retention_pass_only_once_per_slack() {
    let cap = 64 << 10;
    let mut store = TranscriptStore::new(4 << 20, cap);
    for index in 0..4_000 {
        store.append_raw_transcript_entry_classified(
            format!("listing-row-{index}\n").as_bytes(),
            RawEntryClass::CommandOutput,
        );
    }
    store.stream_assistant_chunk(b"reply: ");
    assert!(store.retained_structured_bytes() <= cap);
    let before = FULL_RETENTION_PASSES.with(std::cell::Cell::get);
    let chunk = b"streamed reply text ";
    let chunks = 2_000;
    for _ in 0..chunks {
        store.stream_assistant_chunk(chunk);
        assert!(store.retained_structured_bytes() <= cap);
    }
    let passes = FULL_RETENTION_PASSES.with(std::cell::Cell::get) - before;
    assert!(
        passes * 16 <= chunks,
        "{chunks} streamed chunks past the cap ran {passes} full retention passes"
    );
}

#[test]
fn structured_retention_prunes_old_raw_transcript_entries_past_cap() {
    let mut store = TranscriptStore::new(128, 32);
    for index in 0..8 {
        store.append_raw_transcript_entry_classified(
            format!("entry-{index:02}xxxx\n").as_bytes(),
            RawEntryClass::UnknownRaw,
        );
    }
    assert!(store.retained_structured_bytes() <= 32);
    assert!(store.command.entries.len() < 8);
}

#[test]
fn orphaned_folded_blocks_are_removed_when_their_summary_is_gone() {
    let mut store = TranscriptStore::default();
    store.append_raw_bytes_entry_classified(b"keep\n", RawEntryClass::ToolStatus);
    store
        .command
        .folded_command_blocks
        .push(command_output_runtime::FoldedCommandBlock {
            summary_entry_id: Some(99),
            ..command_output_runtime::FoldedCommandBlock::default()
        });
    assert!(store.enforce_structured_retention_and_report(None));
    assert!(store.command.folded_command_blocks.is_empty());
}

#[test]
fn command_output_blocks_retarget_a_missing_source_anchor() {
    let mut store = TranscriptStore::default();
    let source = store.append_raw_bytes_entry_classified(b"source\n", RawEntryClass::CommandOutput);
    store.command.command_output_blocks.push(CommandOutputBlock::default());
    let block = store.command.command_output_blocks.last_mut().expect("block");
    block.entry_id = Some(99);
    block.source_entry_ids = vec![source];
    assert!(store.enforce_structured_retention_and_report(None));
    assert_eq!(store.command.command_output_blocks[0].entry_id, Some(source));
}

#[test]
fn empty_pruned_range_blocks_without_detail_drop_their_anchors() {
    let mut store = TranscriptStore::default();
    let anchor = store.append_raw_bytes_entry_classified(b"anchor\n", RawEntryClass::CommandOutput);
    store.command.command_output_blocks.push(CommandOutputBlock::default());
    let block = store.command.command_output_blocks.last_mut().expect("block");
    block.entry_id = Some(anchor);
    block.pruned_ranges = vec![command_output_runtime::CommandOutputPrunedRange {
        anchor_entry_id: anchor,
        start_record: 0,
        end_record: 1,
    }];
    assert!(store.enforce_structured_retention_and_report(None));
    assert!(store.command.command_output_blocks.is_empty());
    assert!(store.command.entries.is_empty());
}

#[test]
fn first_user_prompt_inserts_a_leading_newline_when_the_cursor_is_mid_line() {
    let mut store = TranscriptStore {
        cursor_col: 4,
        ..TranscriptStore::default()
    };
    let id = store.write_user_prompt_card(UserTurn::new("hello"), false, &[]);
    assert_eq!(store.command.entries.len(), 2);
    assert!(matches!(
        &store.command.entries[0],
        TranscriptEntry::RawBytes {
            inline_hidden: false,
            class: RawEntryClass::UnknownRaw,
            bytes,
            ..
        } if bytes == b"\n"
    ));
    assert_eq!(id, store.command.entries[1].id());
    assert!(matches!(
        &store.command.entries[1],
        TranscriptEntry::UserTurn { turn, .. } if turn.text == "hello"
    ));
    assert!(!store.transcript.is_empty());
}

#[test]
fn retention_planning_is_required_when_a_replacement_would_exceed_the_cap() {
    let mut store = TranscriptStore::new(usize::MAX, 16);
    let pinned = store.append_pinned_tool_status_atomic(b"pin\n");
    store.append_raw_bytes_entry_classified(b"history\n", RawEntryClass::UnknownRaw);
    store.max_retained_transcript_bytes = store.retained_structured_bytes();
    assert!(store.retention_planning_required(pinned, 64));
    store.max_retained_transcript_bytes = usize::MAX;
    assert!(!store.retention_planning_required(pinned, 4));
}

#[test]
fn folded_command_lines_are_trimmed_when_nothing_else_can_leave() {
    let mut store = TranscriptStore::new(usize::MAX, 4);
    store
        .command
        .folded_command_blocks
        .push(command_output_runtime::FoldedCommandBlock {
            summary_entry_id: None,
            summary_transcript_index: 0,
            lines: vec![command_output_runtime::CommandOutputLine {
                text: b"abcdef".to_vec(),
                ..command_output_runtime::CommandOutputLine::default()
            }],
        });
    assert!(store.enforce_structured_retention_and_report(None));
    assert!(store.command.folded_command_blocks[0].lines.is_empty());
}
