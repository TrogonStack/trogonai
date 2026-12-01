use trogonai_harness_tooling::command_output::Stream;

use super::*;
use crate::command_output_runtime::CommandOutputLine;

#[derive(Default)]
struct TestState {
    entries: Vec<TranscriptEntry>,
    details: Vec<ToolDetailRecord>,
    command_blocks: Vec<CommandOutputBlock>,
    folded_blocks: Vec<FoldedCommandBlock>,
    transcript: Vec<u8>,
    columns: u16,
    mode: PresentationMode,
    max_bytes: usize,
    full: bool,
    replaceable: bool,
    replaceable_start: usize,
}

impl TranscriptPreparationState for TestState {
    fn entries(&self) -> &[TranscriptEntry] {
        &self.entries
    }

    fn tool_details(&self) -> &[ToolDetailRecord] {
        &self.details
    }

    fn command_output_blocks(&self) -> &[CommandOutputBlock] {
        &self.command_blocks
    }

    fn folded_command_blocks(&self) -> &[FoldedCommandBlock] {
        &self.folded_blocks
    }

    fn transcript_bytes(&self) -> &[u8] {
        &self.transcript
    }

    fn columns(&self) -> u16 {
        self.columns
    }

    fn command_output_render_policy(&self) -> CommandOutputRenderPolicy<'_> {
        CommandOutputRenderPolicy::default()
    }

    fn presentation_mode(&self) -> PresentationMode {
        self.mode
    }

    fn max_transcript_bytes(&self) -> usize {
        self.max_bytes
    }

    fn full_transcript_active(&self) -> bool {
        self.full
    }

    fn replaceable_last_line(&self) -> bool {
        self.replaceable
    }

    fn replaceable_start(&self) -> usize {
        self.replaceable_start
    }
}

fn raw(id: u32, text: &str, class: RawEntryClass) -> TranscriptEntry {
    TranscriptEntry::RawBytes {
        id,
        inline_hidden: false,
        created_at_ms: 0,
        bytes: text.as_bytes().to_vec(),
        class,
        lifecycle_pinned: false,
    }
}

fn detail(id: u32, name: &str, kind: trogonai_harness_types::ToolActivityKind) -> ToolDetailRecord {
    ToolDetailRecord {
        entry_id: id,
        created_at_ms: 0,
        tool_name: name.to_owned(),
        captured_command: false,
        activity_kind: Some(kind),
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
    }
}

#[test]
fn entry_indices_preserve_first_matches_for_reordered_sparse_and_maximum_ids() {
    let shapes: &[&[u32]] = &[
        &[],
        &[0],
        &[7, 5, 6, 7, 5],
        &[u32::MAX, 0, u32::MAX],
        &[u32::MAX, u32::MAX - 2, u32::MAX - 1, u32::MAX],
    ];
    for shape in shapes {
        let entries: Vec<_> = shape
            .iter()
            .map(|id| raw(*id, "row", RawEntryClass::UnknownRaw))
            .collect();
        let index = EntryIndices::build::<fn() -> bool>(&entries, None).expect("entry index");
        for id in shape.iter().copied().chain([0, 1, 4, 5, 6, 7, u32::MAX - 1, u32::MAX]) {
            assert_eq!(
                index.get(&id).copied(),
                entries.iter().position(|entry| entry.id() == id)
            );
        }
    }
}

#[test]
fn captured_command_lookup_does_not_skip_an_earlier_nonraw_duplicate() {
    let mut state = TestState {
        columns: 20,
        mode: PresentationMode::Legacy,
        max_bytes: usize::MAX,
        ..TestState::default()
    };
    state.entries.push(TranscriptEntry::UserTurn {
        id: 7,
        created_at_ms: 0,
        inline_hidden: false,
        turn: trogonai_harness_types::UserTurn::new("first owner"),
        skill_tokens: Vec::new(),
    });
    state.entries.push(raw(
        7,
        "later tool status that would be clipped\n",
        RawEntryClass::ToolStatus,
    ));
    let before = prepare_transcript_source(&state, None);
    let mut command = detail(7, "shell", trogonai_harness_types::ToolActivityKind::Command);
    command.captured_command = true;
    state.details.push(command);
    let source = prepare_transcript_source(&state, None);
    assert_eq!(source.bytes, before.bytes);
    assert_eq!(source.line_provenance, before.line_provenance);
    assert_eq!(source.cache_origin_untrimmed, before.cache_origin_untrimmed);
    assert_eq!(
        source.recorded_entries_authoritative,
        before.recorded_entries_authoritative
    );
}

#[test]
fn captured_status_preparation_keeps_sparse_and_maximum_id_output() {
    for ids in [[u32::MAX, 0], [u32::MAX, u32::MAX - 1]] {
        let mut state = TestState {
            columns: 12,
            mode: PresentationMode::Legacy,
            max_bytes: usize::MAX,
            ..TestState::default()
        };
        for id in ids {
            state
                .entries
                .push(raw(id, "captured long status\n", RawEntryClass::ToolStatus));
            let mut command = detail(id, "shell", trogonai_harness_types::ToolActivityKind::Command);
            command.captured_command = true;
            state.details.push(command);
        }
        let source = prepare_transcript_source(&state, None);
        let expected = transcript_blocks::format_compact_command_status(b"captured long status\n", 12);
        let expected_line = transcript_blocks::strip_trailing_newline(&expected);
        assert_eq!(
            source
                .bytes
                .split(|byte| *byte == b'\n')
                .filter(|line| *line == expected_line)
                .count(),
            2
        );
        for id in ids {
            assert!(
                source
                    .line_provenance
                    .iter()
                    .any(|line| matches!(line, LineProvenance::Entry { entry_id, .. } if *entry_id == id))
            );
        }
    }
}

#[test]
fn override_index_interruptions_do_not_publish_partial_preparation() {
    let mut state = TestState {
        columns: 80,
        max_bytes: usize::MAX,
        ..TestState::default()
    };
    state.entries = (0..8200)
        .map(|id| raw(id, "row\n", RawEntryClass::UnknownRaw))
        .collect();
    state
        .details
        .push(detail(0, "read", trogonai_harness_types::ToolActivityKind::Read));
    for stop_at in [1, 3, 6] {
        let mut polls = 0;
        let mut checkpoint = BuildCheckpoint::init(|| {
            polls += 1;
            polls == stop_at
        });
        let result = prepare_transcript_source_interruptible(&state, None, None, None, Some(&mut checkpoint));
        assert!(matches!(result, Err(BuildCheckpointError::InputPending)));
        assert_eq!(polls, stop_at);
    }
    state.details.clear();
    assert!(build_command_output_overrides(&state).items.is_empty());
    state.columns = 0;
    state
        .details
        .push(detail(0, "read", trogonai_harness_types::ToolActivityKind::Read));
    assert!(build_command_output_overrides(&state).items.is_empty());
}

#[test]
fn command_output_override_preserves_a_hidden_projection_entry() {
    let overrides = CommandOutputOverrides {
        items: vec![CommandOutputOverride {
            entry_id: 7,
            kind: TranscriptBlockKind::CommandOutput,
            bytes: b"replacement\n".to_vec(),
        }],
        entry_indices: EntryIndices::Sparse(HashMap::from([(7, 0)])),
    };
    let mut actions = vec![ProjectionAction::Hide];
    apply_command_output_overrides(&mut actions, &overrides);
    assert_eq!(actions[0], ProjectionAction::Hide);
}

#[test]
fn minimal_projection_borrows_no_command_output_override_storage() {
    let mut state = TestState {
        columns: 80,
        mode: PresentationMode::Minimal,
        max_bytes: usize::MAX,
        ..TestState::default()
    };
    state.entries.push(raw(1, "original\n", RawEntryClass::UnknownRaw));
    let mut block = CommandOutputBlock::default();
    block.entry_id = Some(1);
    block.total_lines = 1;
    block.retained_text_bytes = "replacement\n".len();
    block.lines = vec![CommandOutputLine {
        stream: Stream::Stdout,
        text: b"replacement\n".to_vec(),
        entry_id: Some(1),
        terminated: true,
        ..CommandOutputLine::default()
    }];
    state.command_blocks.push(block);
    let bytes = render_compact_transcript_bytes(&state);
    assert!(bytes.windows("replacement".len()).any(|part| part == b"replacement"));
}

#[test]
fn raw_cache_tail_rebases_folded_indices_and_partial_lines() {
    let mut state = TestState {
        transcript: b"removed-summary\nretained-summary".to_vec(),
        columns: 80,
        mode: PresentationMode::Legacy,
        max_bytes: "retained-summary".len() + 1,
        full: true,
        ..TestState::default()
    };
    state.folded_blocks = vec![
        FoldedCommandBlock {
            summary_transcript_index: 1,
            ..FoldedCommandBlock::default()
        },
        FoldedCommandBlock {
            summary_transcript_index: 2,
            lines: vec![CommandOutputLine {
                text: b"retained-output".to_vec(),
                ..CommandOutputLine::default()
            }],
            ..FoldedCommandBlock::default()
        },
    ];
    let source = prepare_transcript_source(&state, None);
    assert_eq!(source.bytes, b"retained-summary");
    assert_eq!(source.folded_summary_indices, [0, 1]);
    assert_eq!(
        visible_transcript_line_count_from_source(
            &state,
            source_line_count(&source.bytes),
            &source.folded_summary_indices,
        ),
        1
    );

    state.max_bytes = 4;
    let partial = prepare_transcript_source(&state, None);
    assert_eq!(partial.bytes, b"mary");
    assert_eq!(partial.folded_summary_indices, [0, 0]);
}

#[test]
fn semantic_entries_remain_authoritative_beyond_the_cache_limit() {
    let state = TestState {
        entries: vec![
            raw(1, "prefix\n", RawEntryClass::CommandOutput),
            raw(2, "0123456789", RawEntryClass::CommandOutput),
        ],
        columns: 80,
        mode: PresentationMode::Legacy,
        max_bytes: 4,
        replaceable: true,
        replaceable_start: 0,
        ..TestState::default()
    };
    let source = prepare_transcript_source(&state, None);
    assert_eq!(source.bytes, b"prefix\n0123456789");
    assert!(source.recorded_entries_authoritative);
    assert!(source.replaceable_last_line);
    assert_eq!(source.replaceable_start, "prefix\n".len());
}

#[test]
fn compact_tool_groups_preserve_each_physical_row_identity() {
    let state = TestState {
        entries: vec![
            raw(1, "Read source\n", RawEntryClass::ToolStatus),
            raw(2, "Edited source\n", RawEntryClass::ToolStatus),
        ],
        details: vec![
            detail(1, "read_file", trogonai_harness_types::ToolActivityKind::Read),
            detail(2, "edit_file", trogonai_harness_types::ToolActivityKind::Edit),
        ],
        columns: 80,
        mode: PresentationMode::Minimal,
        max_bytes: usize::MAX,
        ..TestState::default()
    };

    let source = prepare_transcript_source(&state, None);

    assert_eq!(
        source.line_provenance,
        [
            LineProvenance::Entry {
                entry_id: 1,
                entry_class: transcript_blocks::TranscriptEntryClass::ToolStatus,
                projection_part: transcript_blocks::ProjectionPart::GroupHeader,
            },
            LineProvenance::Entry {
                entry_id: 1,
                entry_class: transcript_blocks::TranscriptEntryClass::ToolStatus,
                projection_part: transcript_blocks::ProjectionPart::GroupChild,
            },
            LineProvenance::Entry {
                entry_id: 2,
                entry_class: transcript_blocks::TranscriptEntryClass::ToolStatus,
                projection_part: transcript_blocks::ProjectionPart::GroupChild,
            },
        ]
    );
}

#[test]
fn omitted_entry_does_not_change_durable_entries() {
    let state = TestState {
        entries: vec![
            raw(1, "before\n", RawEntryClass::SubagentStatus),
            raw(2, "running\n", RawEntryClass::ToolStatus),
            raw(3, "after\n", RawEntryClass::SubagentStatus),
        ],
        columns: 80,
        mode: PresentationMode::Legacy,
        max_bytes: usize::MAX,
        ..TestState::default()
    };
    let source = prepare_transcript_source_omitting_entry(&state, 2);
    assert!(!source.bytes.windows(7).any(|part| part == b"running"));
    assert!(source.bytes.windows(6).any(|part| part == b"before"));
    assert!(source.bytes.windows(5).any(|part| part == b"after"));
    assert!(!source.cache_origin_untrimmed);
    assert_eq!(state.entries.len(), 3);
}

#[test]
fn indexed_full_transcript_window_source_builds_line_index_once() {
    let mut source = prepare_indexed_full_transcript_window_source_interruptible::<fn() -> bool>(
        b"first\nsecond".to_vec(),
        80,
        None,
    )
    .expect("no checkpoint can report pending input");
    assert_eq!(source.hard_line_starts, [0, 6]);
    assert_eq!(source.transcript_line_visual_rows, [1, 1]);
    assert_eq!(source.preview.natural_visual_rows, 2);
    let starts = source.hard_line_starts.clone();
    source.ensure_line_index();
    assert_eq!(source.hard_line_starts, starts);
}

#[test]
fn line_index_is_built_once_from_owned_bytes() {
    let state = TestState {
        entries: vec![raw(1, "first\nsecond", RawEntryClass::UnknownRaw)],
        columns: 80,
        mode: PresentationMode::Legacy,
        max_bytes: usize::MAX,
        ..TestState::default()
    };
    let mut source = prepare_transcript_source(&state, None);
    source.ensure_line_index();
    assert_eq!(source.hard_line_starts, [0, 6]);
    assert_eq!(source.transcript_line_visual_rows, [1, 1]);
    assert_eq!(source.transcript_visual_row_offsets, [0, 1, 2]);
    let starts = source.hard_line_starts.clone();
    source.ensure_line_index();
    assert_eq!(source.hard_line_starts, starts);
}
