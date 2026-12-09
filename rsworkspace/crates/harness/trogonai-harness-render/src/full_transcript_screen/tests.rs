use std::future::Future;
use std::task::{Context, Poll, Waker};

use trogonai_harness_types::{ToolActivityKind, ToolOutcomeKind};

use super::*;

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

fn detail(entry_id: u32, tool_name: &str) -> ToolDetailRecord {
    ToolDetailRecord {
        entry_id,
        created_at_ms: 0,
        tool_name: tool_name.to_owned(),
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
    }
}

fn tool_status(id: u32, bytes: &str) -> TranscriptEntry {
    TranscriptEntry::RawBytes {
        id,
        inline_hidden: false,
        created_at_ms: 0,
        bytes: bytes.as_bytes().to_vec(),
        class: RawEntryClass::ToolStatus,
        lifecycle_pinned: false,
    }
}

fn paint_projection_rows(projection: &mut Projection, columns: u16) -> String {
    let measurement = block_on(measure_projection(projection, None, None, columns)).expect("measurement");
    let rows = u16::try_from(measurement.total_rows).expect("row count");
    let source = block_on(render_projection_viewport_source(
        projection, None, None, columns, rows, 0,
    ))
    .expect("viewport");
    let mut grid = trogonai_harness_terminal::engine::Grid::new(columns, rows).expect("valid grid");
    grid.feed(&source).expect("valid terminal output");
    let mut painted = String::new();
    for row in 1..=rows {
        grid.row_text_trimmed(row, &mut painted);
        painted.push('\n');
    }
    painted
}

fn compact_painted_text(text: &str) -> String {
    text.chars()
        .filter(|character| !matches!(character, '\u{2502}' | '\u{251c}' | '\u{2514}' | ' ' | '\n'))
        .collect()
}

mod constants;
use constants::SESSION_LAUNCH;

#[test]
fn full_projection_wraps_a_long_tool_status_instead_of_clipping_it() {
    let entries = [tool_status(
        1,
        "\u{25cf} Searched a deliberately long query that reaches FULL_STATUS_TAIL\n",
    )];
    let mut projection =
        build_projection(&entries, &[], &[], Styles::default(), 24, None).expect("the projection builds");
    let painted = paint_projection_rows(&mut projection, 24);

    assert!(painted.contains("\u{2514} Searched a"), "{painted}");
    assert!(painted.contains("\n  "), "{painted}");
    assert!(painted.contains("FULL_STATUS_TAIL"), "{painted}");
    assert!(!painted.contains('\u{2026}'), "{painted}");
}

#[test]
fn full_projection_shows_a_terminal_session_launch_command_in_full() {
    let entries = [tool_status(
        1,
        &format!("\u{25cf} Observed {}...\n", &SESSION_LAUNCH[..109]),
    )];
    let mut shell = detail(1, "shell");
    shell.activity_kind = Some(ToolActivityKind::Command);
    shell.arguments_json = Some(r#"{"action":"interact","session_id":"shell-922"}"#.to_owned());
    shell.command_display = Some(SESSION_LAUNCH.to_owned());
    shell.command_action_label = Some("Observed".to_owned());
    shell.outcome = Some(ToolOutcomeKind::Completed);

    let mut projection =
        build_projection(&entries, &[shell], &[], Styles::default(), 60, None).expect("the projection builds");
    let painted = paint_projection_rows(&mut projection, 60);

    assert!(painted.contains("\u{2514} Observed cd . && python3"), "{painted}");
    assert!(
        compact_painted_text(&painted).contains(&compact_painted_text(&format!("Observed {SESSION_LAUNCH}"))),
        "{painted}"
    );
    assert!(!painted.contains('\u{2026}'), "{painted}");
    assert!(!painted.contains("..."), "{painted}");
    assert!(painted.contains("action: interact"), "{painted}");
    assert!(painted.contains("session_id: shell-922"), "{painted}");
}

#[test]
fn full_projection_keeps_semantic_arguments_beside_a_wrapped_tool_heading() {
    let command = "printf a deliberately long command with FULL_ARGUMENT_TAIL";
    let entries = [tool_status(1, &format!("\u{25cf} Ran {command}\n"))];
    let mut terminal = detail(1, "terminal");
    terminal.captured_command = true;
    terminal.arguments_json = Some(format!(
        r#"{{"action":"exec","command":"{command}","profile":"clean"}}"#
    ));
    terminal.outcome = Some(ToolOutcomeKind::Completed);

    let mut projection =
        build_projection(&entries, &[terminal], &[], Styles::default(), 24, None).expect("the projection builds");
    let painted = paint_projection_rows(&mut projection, 24);

    assert!(painted.contains("FULL_ARGUMENT_TAIL"), "{painted}");
    assert!(!painted.contains('\u{2026}'), "{painted}");
    assert!(painted.contains("command: printf"), "{painted}");
    assert!(!painted.contains("action: exec"), "{painted}");
    assert!(painted.contains("profile: clean"), "{painted}");
    assert!(!painted.contains("{\"command\""), "{painted}");
}

#[test]
fn full_projection_keeps_short_session_input_that_a_long_heading_contains_by_chance() {
    let launch = &SESSION_LAUNCH[..SESSION_LAUNCH.len() - " LAUNCH_COMMAND_TAIL".len()];
    let entries = [tool_status(
        1,
        &format!("\u{25cf} Sent input to {}...\n", &launch[..100]),
    )];
    let mut shell = detail(1, "shell");
    shell.activity_kind = Some(ToolActivityKind::Command);
    shell.arguments_json = Some(r#"{"action":"interact","session_id":"shell-922","chars":"y"}"#.to_owned());
    shell.command_display = Some(launch.to_owned());
    shell.command_action_label = Some("Sent input to".to_owned());
    shell.outcome = Some(ToolOutcomeKind::Completed);

    let mut projection =
        build_projection(&entries, &[shell], &[], Styles::default(), 80, None).expect("the projection builds");
    let painted = paint_projection_rows(&mut projection, 80);

    assert!(painted.contains("Sent input to cd . && python3"), "{painted}");
    assert!(painted.contains("chars: y"), "{painted}");
    assert!(painted.contains("session_id: shell-922"), "{painted}");
}

#[test]
fn full_projection_keeps_arguments_that_appear_only_past_the_first_status_line() {
    let entries = [tool_status(1, "\u{25cf} Read notes\n  SECOND_LINE_ARGUMENT\n")];
    let mut read = detail(1, "read_file");
    read.arguments_json = Some(r#"{"path":"SECOND_LINE_ARGUMENT"}"#.to_owned());
    read.outcome = Some(ToolOutcomeKind::Completed);

    let mut projection =
        build_projection(&entries, &[read], &[], Styles::default(), 80, None).expect("the projection builds");
    let painted = paint_projection_rows(&mut projection, 80);

    assert!(painted.contains("path: SECOND_LINE_ARGUMENT"), "{painted}");
}

#[test]
fn projection_composition_emits_metadata_headers_before_entries() {
    let _zone = trogonai_harness_types::local_time::pin_zone(trogonai_harness_types::local_time::Zone::utc());
    let entries = [TranscriptEntry::UserTurn {
        id: 1,
        inline_hidden: false,
        created_at_ms: 1_704_164_645_006,
        turn: trogonai_harness_types::UserTurn::new("hello"),
        skill_tokens: Vec::new(),
    }];
    let mut projection =
        build_projection(&entries, &[], &[], Styles::default(), 80, None).expect("the projection builds");
    let rendered =
        block_on(render_projection_viewport_source(&mut projection, None, None, 80, 4, 0)).expect("viewport");
    let rendered = std::str::from_utf8(&rendered).expect("utf8");
    assert!(rendered.contains("2024-01-02 03:04:05.006 UTC · Prompt"));
    assert!(rendered.contains("hello"));
}

#[test]
fn bounded_viewport_render_rejects_output_larger_than_max_bytes() {
    let entries = [TranscriptEntry::UserTurn {
        id: 1,
        inline_hidden: false,
        created_at_ms: 1_704_164_645_006,
        turn: trogonai_harness_types::UserTurn::new("hello"),
        skill_tokens: Vec::new(),
    }];
    let mut projection =
        build_projection(&entries, &[], &[], Styles::default(), 80, None).expect("the projection builds");
    let error = block_on(render_projection_viewport_source_bounded_interruptible::<fn() -> bool>(
        &mut projection,
        None,
        None,
        80,
        1,
        0,
        16,
        None,
    ))
    .expect_err("a tiny byte cap cannot fit the metadata header and body");
    assert!(matches!(
        error,
        ProjectionRenderError::Projection(ProjectionError::PreparedWindowTooLarge)
    ));
}

#[test]
fn projection_composition_interleaves_entry_detail_and_anchor_geometry() {
    let entries = [
        TranscriptEntry::RawBytes {
            id: 1,
            inline_hidden: false,
            created_at_ms: 0,
            bytes: b"tool".to_vec(),
            class: RawEntryClass::ToolStatus,
            lifecycle_pinned: false,
        },
        TranscriptEntry::RawBytes {
            id: 2,
            inline_hidden: false,
            created_at_ms: 1,
            bytes: b"tail".to_vec(),
            class: RawEntryClass::UnknownRaw,
            lifecycle_pinned: false,
        },
    ];
    let mut tool = detail(1, "read_file");
    tool.result = Some("<content>\nexpanded\n</content>".to_owned());
    let details = [tool];
    let actions = [ProjectionAction::Keep, ProjectionAction::Keep];
    let mut projection = build_projection_for_depth_with_entry_actions_interruptible::<fn() -> bool>(
        ProjectionBuild {
            entries: &entries,
            details: &details,
            command_blocks: &[],
            styles: Styles::default(),
            columns: 80,
            anchor_entry_id: Some(2),
            depth: DetailDepth::Full,
            full_diff_resolver: None,
        },
        &actions,
        None,
    )
    .expect("projection");
    let rendered = block_on(render_projection_viewport_source(
        &mut projection,
        None,
        None,
        80,
        20,
        0,
    ))
    .expect("viewport");

    assert!(rendered.windows(4).any(|part| part == b"tool"));
    assert!(rendered.windows(8).any(|part| part == b"expanded"));
    assert!(rendered.windows(4).any(|part| part == b"tail"));
    let measured = block_on(measure_projection(&mut projection, None, None, 80)).expect("measurement");
    assert_eq!(
        measured.anchor_row,
        measured
            .item_rows
            .iter()
            .find(|row| row.entry_id == 2)
            .map(|row| row.row)
    );
}

#[test]
fn projection_composition_replaces_owned_command_entries_once() {
    let entries = [TranscriptEntry::RawBytes {
        id: 7,
        inline_hidden: false,
        created_at_ms: 0,
        bytes: b"stale command bytes".to_vec(),
        class: RawEntryClass::CommandOutput,
        lifecycle_pinned: false,
    }];
    let mut block = CommandOutputBlock::default();
    block.entry_id = Some(7);
    block.total_lines = 1;
    block.source_entry_ids.push(7);
    block.lines.push(Default::default());
    block.lines[0].text = b"canonical".to_vec();
    block.lines[0].visible = true;
    block.lines[0].entry_id = Some(7);

    let projection =
        build_projection(&entries, &[], &[block], Styles::default(), 80, None).expect("the projection builds");
    let static_bytes = projection
        .segments
        .iter()
        .filter_map(|segment| match segment {
            Segment::Static(bytes) => Some(bytes.as_slice()),
            Segment::StoredResult(_) => None,
        })
        .flatten()
        .copied()
        .collect::<Vec<_>>();

    assert!(static_bytes.windows(9).any(|part| part == b"canonical"));
    assert!(
        !static_bytes
            .windows(b"stale command bytes".len())
            .any(|part| part == b"stale command bytes")
    );
}

#[test]
fn detail_depth_defaults_to_full() {
    assert_eq!(DetailDepth::default(), DetailDepth::Full);
}

#[test]
fn repositioned_entries_are_found_by_transcript_order() {
    let mut projection = Projection::default();
    projection.mark_entry(2);
    projection.push_static(b"second\n".to_vec());
    projection.mark_entry(3);
    projection.push_static(b"third\n".to_vec());
    projection.mark_entry(1);
    projection.push_static(b"first\n".to_vec());

    assert_eq!(projection.boundary_index_for_entry(1), Some(2));
    assert_eq!(projection.retained_context_entry_id(1), Some(1));
}

#[test]
fn the_latest_duplicate_entry_boundary_wins() {
    let mut projection = Projection::default();
    projection.mark_entry(7);
    projection.push_static(b"old\n".to_vec());
    projection.mark_entry(7);
    projection.push_static(b"new\n".to_vec());

    assert_eq!(projection.boundary_index_for_entry(7), Some(1));
}

#[test]
fn empty_boundaries_retain_the_nearest_preceding_context() {
    let mut projection = Projection::default();
    projection.mark_entry(1);
    projection.push_static(b"context\n".to_vec());
    projection.mark_entry(2);
    projection.mark_entry(3);
    projection.push_static(b"\r\n".to_vec());

    assert_eq!(projection.retained_context_entry_id(2), Some(1));
    assert_eq!(projection.retained_context_entry_id(3), Some(1));
}

#[test]
fn a_stored_result_boundary_counts_as_content() {
    let mut projection = Projection::default();
    projection.mark_entry(1);
    projection.push_stored_result_boundary();

    assert_eq!(projection.retained_context_entry_id(1), Some(1));
}

#[test]
fn window_start_skips_checkpoints_inside_the_selected_row() {
    let mut projection = Projection::default();
    projection.push_static(b"one".to_vec());
    projection.push_static(b"two".to_vec());
    projection.push_static(b"three".to_vec());
    projection.record_measurement(
        20,
        3,
        None,
        Vec::new(),
        vec![
            ProjectionCheckpoint::default(),
            ProjectionCheckpoint {
                row: 1,
                column: 4,
                row_has_bytes: true,
            },
            ProjectionCheckpoint {
                row: 2,
                column: 1,
                row_has_bytes: false,
            },
        ],
    );

    assert_eq!(projection.window_start(20, 1).segment_index, 0);
    assert_eq!(projection.window_start(20, 2).segment_index, 2);
    assert_eq!(projection.window_start(10, 2), ProjectionWindowStart::default());
}

#[test]
fn replacing_a_suffix_moves_segments_boundaries_and_anchor() {
    let mut projection = Projection::default();
    projection.mark_entry(1);
    projection.push_static(b"one\n".to_vec());
    projection.mark_entry(2);
    projection.push_static(b"old\n".to_vec());

    let mut suffix = Projection::default();
    suffix.mark_entry(2);
    suffix.push_static(b"new\n".to_vec());
    suffix.mark_entry(3);
    suffix.mark_anchor();
    suffix.push_static(b"three\n".to_vec());

    assert!(projection.replace_from_entry(2, &mut suffix));
    assert!(suffix.segments.is_empty());
    assert!(suffix.item_boundaries.is_empty());
    assert_eq!(projection.anchor_segment_index, Some(2));
    assert_eq!(projection.retained_context_entry_id(3), Some(3));
    assert_eq!(
        projection.segments,
        vec![
            Segment::Static(b"one\n".to_vec()),
            Segment::Static(b"new\n".to_vec()),
            Segment::Static(b"three\n".to_vec()),
        ]
    );
}

#[test]
fn replacing_an_unknown_entry_changes_nothing() {
    let mut projection = Projection::default();
    projection.mark_entry(1);
    projection.push_static(b"one\n".to_vec());
    let before = projection.clone();
    let mut suffix = Projection::default();
    suffix.push_static(b"other\n".to_vec());

    assert!(!projection.replace_from_entry(99, &mut suffix));
    assert_eq!(projection, before);
    assert_eq!(suffix.segments.len(), 1);
}

#[test]
fn replacing_a_suffix_preserves_only_a_valid_measurement_prefix() {
    let mut projection = Projection::default();
    projection.mark_anchor();
    projection.mark_entry(1);
    projection.push_static(b"one\n".to_vec());
    projection.mark_entry(2);
    projection.push_static(b"two\n".to_vec());
    projection.record_measurement(
        80,
        2,
        Some(0),
        vec![
            ProjectionItemRow { entry_id: 1, row: 0 },
            ProjectionItemRow { entry_id: 2, row: 1 },
        ],
        vec![
            ProjectionCheckpoint::default(),
            ProjectionCheckpoint {
                row: 1,
                column: 1,
                row_has_bytes: false,
            },
        ],
    );

    let mut suffix = Projection::default();
    suffix.mark_entry(2);
    suffix.push_static(b"replacement\n".to_vec());
    assert!(projection.replace_from_entry(2, &mut suffix));

    assert_eq!(projection.measurement_columns, None);
    assert_eq!(
        projection.measurement_prefix,
        Some(ProjectionMeasurementPrefix {
            columns: 80,
            segment_count: 1,
            item_count: 1,
            checkpoint: ProjectionCheckpoint {
                row: 1,
                column: 1,
                row_has_bytes: false,
            },
            anchor_row: Some(0),
        })
    );
}

#[test]
fn static_projection_measurement_and_window_share_carriage_return_geometry() {
    let mut projection = Projection::default();
    projection.push_static(b"AAAAAAAAA\rBB\n".to_vec());

    let measurement = projection
        .measure_static_interruptible::<fn() -> bool>(10, None)
        .expect("measurement");
    assert_eq!(measurement.total_rows, 1);
    assert_eq!(
        projection
            .render_static_window_interruptible::<fn() -> bool>(10, 1, 0, None)
            .expect("window"),
        b"AAAAAAAAA\rBB\n"
    );
}

#[test]
fn static_projection_window_applies_positional_tabs_and_preserves_source_bytes() {
    let mut projection = Projection::default();
    projection.push_static(b"1234567\tXYZ\n".to_vec());
    let measurement = projection
        .measure_static_interruptible::<fn() -> bool>(10, None)
        .expect("measurement");

    assert_eq!(measurement.total_rows, 2);
    assert_eq!(
        projection
            .render_static_window_interruptible::<fn() -> bool>(10, 2, 0, None)
            .expect("full window"),
        b"1234567\tXYZ\n"
    );
    assert_eq!(
        projection
            .render_static_window_interruptible::<fn() -> bool>(10, 1, 1, None)
            .expect("wrapped tail"),
        b"Z\n"
    );
}

#[test]
fn static_projection_window_handles_offsets_at_and_past_the_tail() {
    let mut projection = Projection::default();
    projection.push_static(b"one\ntwo\nthree\n".to_vec());
    let measurement = projection
        .measure_static_interruptible::<fn() -> bool>(10, None)
        .expect("measurement");
    assert_eq!(measurement.total_rows, 3);

    assert_eq!(
        projection
            .render_static_window_interruptible::<fn() -> bool>(10, 5, 2, None)
            .expect("tail"),
        b"three\n"
    );
    assert!(
        projection
            .render_static_window_interruptible::<fn() -> bool>(10, 5, 103, None)
            .expect("past end")
            .is_empty()
    );
}

#[test]
fn persisted_projection_pipeline_measures_and_renders_static_segments_identically() {
    let mut projection = Projection::default();
    projection.mark_entry(11);
    projection.push_static(b"one\ntwo\nthree\n".to_vec());

    let measurement = block_on(measure_projection(&mut projection, None, None, 10)).expect("measurement");
    assert_eq!(measurement.total_rows, 3);
    assert_eq!(measurement.item_rows, vec![ProjectionItemRow { entry_id: 11, row: 0 }]);
    assert_eq!(
        block_on(render_projection_viewport_source(&mut projection, None, None, 10, 1, 1,)).expect("window"),
        b"two\n"
    );
}

#[test]
fn viewport_selector_uses_the_measurement_from_the_rendered_projection() {
    struct TailSelector;

    impl ViewportOffsetSelector for TailSelector {
        fn select_offset(&mut self, measurement: &ProjectionMeasurement, visible_rows: u16) -> u32 {
            measurement.total_rows.saturating_sub(u32::from(visible_rows))
        }
    }

    let mut projection = Projection::default();
    projection.push_static(b"one\ntwo\nthree\n".to_vec());
    let rendered = block_on(render_projection_viewport_source_with_selector(
        &mut projection,
        None,
        None,
        10,
        2,
        &mut TailSelector,
    ))
    .expect("selected viewport");

    assert_eq!(rendered, b"two\nthree\n");
}

#[test]
fn missing_capability_degrades_a_stored_segment_to_its_safe_preview() {
    let mut projection = Projection::default();
    let mut stored = StoredResult::unavailable_placeholder();
    stored.unavailable = false;
    stored.handle = "missing".to_owned();
    stored.preview = Some("<content>\nkept\n</content>".to_owned());
    projection.push_stored_result(stored);

    let rendered =
        block_on(render_projection_viewport_source(&mut projection, None, None, 80, 8, 0)).expect("degraded window");
    assert!(rendered.windows(4).any(|part| part == b"kept"));
    assert!(
        rendered
            .windows(b"Full saved result unavailable.".len())
            .any(|part| part == b"Full saved result unavailable.")
    );
}

#[test]
fn static_projection_measurement_can_be_interrupted_and_retried() {
    let mut projection = Projection::default();
    projection.push_static(vec![b'x'; 16 * 1024]);
    let mut checkpoint = BuildCheckpoint::init(|| true);
    assert_eq!(
        projection.measure_static_interruptible(80, Some(&mut checkpoint)),
        Err(ProjectionError::InputPending(BuildCheckpointError::InputPending))
    );
    let completed = projection
        .measure_static_interruptible::<fn() -> bool>(80, None)
        .expect("retry");
    assert!(completed.total_rows > 0);
}

#[test]
fn review_line_count_preserves_blank_rows_and_unterminated_tails() {
    for (bytes, lines) in [
        (&b""[..], 0),
        (&b"\n"[..], 1),
        (&b"\n\n"[..], 2),
        (&b"one\n\n"[..], 2),
        (&b"one\n\nthree"[..], 3),
        (&b"one\n\nthree\nfour"[..], 4),
        (&b"one\n\nthree\nfour\n"[..], 4),
    ] {
        assert_eq!(logical_line_count(bytes), lines);
    }

    assert_eq!(
        prefix_through_logical_lines(b"one\n\nthree\nfour\n", 3),
        b"one\n\nthree\n"
    );
    let rendered = render_review_preview(b"one\n\nthree\nfour\n", Styles::default());
    assert!(rendered.windows(b"4 lines".len()).any(|part| part == b"4 lines"));
    assert!(
        rendered
            .windows(b"1 more line".len())
            .any(|part| part == b"1 more line")
    );
    assert!(!rendered.windows(b"four".len()).any(|part| part == b"four"));
}

#[test]
fn terminal_safe_indentation_retains_line_boundaries_and_expands_tabs() {
    assert_eq!(
        terminal_safe_indented(b"one\t\x1b[2J\nthree", b"  ", b"<r>"),
        b"  one    \\x1b[2J<r>\n  three<r>"
    );
}

#[test]
fn secondary_rail_keeps_the_connector_primary() {
    let styles = Styles {
        reset_style: b"<reset>",
        dim_style: b"<dim>",
        ..Styles::default()
    };
    assert_eq!(
        secondary_prefixed_line(styles, "│  ".as_bytes(), b"value"),
        "<reset>│<dim>  value<reset>\n".as_bytes()
    );
    assert_eq!(
        secondary_rail_line(styles, b" metadata"),
        "<reset>│<dim> metadata<reset>\n".as_bytes()
    );
}

#[test]
fn stored_result_selection_prefers_replay_then_artifact_then_result() {
    let mut command = detail(1, "run_command");
    command.result = Some("preview".to_owned());
    command.result_handle = Some("result".to_owned());
    command.command_artifact_handle = Some("artifact".to_owned());
    command.command_output_replay = Some(CommandOutputReplay::Available(
        trogonai_harness_types::CommandOutputReplayDescriptor {
            handle: "replay".to_owned(),
            framed_bytes: 42,
        },
    ));

    let full = stored_result_for_detail(&command).expect("full source");
    assert_eq!(full.kind, StoredResultKind::CommandReplay);
    assert_eq!(full.handle, "replay");
    assert_eq!(full.fallback_artifact_handle.as_deref(), Some("artifact"));
    assert_eq!(full.fallback_handle.as_deref(), Some("result"));

    let review = review_stored_result_for_detail(&command).expect("review source");
    assert_eq!(review.kind, StoredResultKind::CommandArtifact);
    assert_eq!(review.handle, "artifact");
}

#[test]
fn unavailable_replay_retains_a_permanent_degradation_marker() {
    let mut command = detail(1, "run_command");
    command.result = Some("safe fallback".to_owned());
    command.command_output_replay = Some(CommandOutputReplay::Unavailable);

    let stored = stored_result_for_detail(&command).expect("unavailable descriptor");
    assert_eq!(stored.kind, StoredResultKind::CommandReplay);
    assert!(stored.unavailable);
    assert!(stored.required_replay_unavailable);
    assert_eq!(stored.preview.as_deref(), Some("safe fallback"));
}

#[test]
fn stored_result_degradation_is_one_way_and_bounded() {
    let mut command = detail(1, "run_command");
    command.result_handle = Some("result".to_owned());
    command.command_artifact_handle = Some("artifact".to_owned());
    command.command_output_replay = Some(CommandOutputReplay::Available(
        trogonai_harness_types::CommandOutputReplayDescriptor {
            handle: "replay".to_owned(),
            framed_bytes: 42,
        },
    ));
    let mut stored = stored_result_for_detail(&command).expect("stored source");

    assert_eq!(degrade_stored_result(&mut stored), StoredResultDegradation::Retry);
    assert_eq!(stored.kind, StoredResultKind::CommandArtifact);
    assert_eq!(stored.handle, "artifact");
    assert_eq!(degrade_stored_result(&mut stored), StoredResultDegradation::Retry);
    assert_eq!(stored.kind, StoredResultKind::CommandResult);
    assert_eq!(stored.handle, "result");
    assert_eq!(degrade_stored_result(&mut stored), StoredResultDegradation::Unavailable);
    assert!(stored.unavailable);
}

#[test]
fn projection_source_index_resolves_direct_command_associations() {
    let mut block = CommandOutputBlock::default();
    block.entry_id = Some(20);
    block.retention_overflow = true;
    block.source_entry_ids.push(21);
    let mut command = detail(10, "run_command");
    command.command_output_entry_id = Some(20);
    let details = [command];
    let blocks = [block];

    let index = ProjectionSourceIndex::build(&details, &blocks);
    assert_eq!(index.detail_for_entry(10), Some(&details[0]));
    assert_eq!(index.command_block_index_for_entry(20), Some(0));
    assert_eq!(index.command_block_index_for_detail(&details[0]), Some(0));
    assert!(index.command_source_owned(21));
}

#[test]
fn command_record_helpers_preserve_legacy_ordinals_and_pruned_ranges() {
    let mut block = CommandOutputBlock::default();
    block.entry_id = Some(5);
    block.retention_overflow = true;
    block.overflow_line_index = Some(2);
    block.lines.push(Default::default());
    block.lines.push(Default::default());
    block.lines[0].entry_id = Some(7);
    block.lines[1].entry_id = Some(8);
    block.pruned_ranges.push(CommandOutputPrunedRange {
        anchor_entry_id: 9,
        start_record: 2,
        end_record: 4,
    });

    assert_eq!(command_line_record_ordinal(&block, 0), 0);
    assert_eq!(command_line_record_ordinal(&block, 1), 1);
    assert_eq!(command_deferred_anchor_entry_id(&block), Some(9));
    assert_eq!(stable_command_record_count(&block), 2);
    assert_eq!(pruned_range_covering_record(&block, 3), Some(block.pruned_ranges[0]));
    assert_eq!(next_pruned_range_start(&block, 1, 5), Some(2));
    assert_eq!(represented_command_record_end(&block, 2), 4);
}

#[test]
fn inline_command_result_omits_envelopes_and_supports_absolute_ranges() {
    let result = "exit_code=0\n<stdout>\nfirst\nsecond\n</stdout>\n";
    let mut all = Vec::new();
    assert!(append_inline_command_result(&mut all, Styles::default(), result, 80));
    assert!(all.windows(5).any(|part| part == b"first"));
    assert!(all.windows(6).any(|part| part == b"second"));
    assert!(!all.windows(8).any(|part| part == b"<stdout>"));

    let mut second = Vec::new();
    assert!(append_inline_command_result_range(
        &mut second,
        Styles::default(),
        result,
        80,
        1,
        2,
    ));
    assert!(!second.windows(5).any(|part| part == b"first"));
    assert!(second.windows(6).any(|part| part == b"second"));
}

#[test]
fn malformed_inline_command_result_is_not_guessed() {
    let mut output = Vec::new();
    assert!(!append_inline_command_result(
        &mut output,
        Styles::default(),
        "exit_code=0\n<stdout>\npartial",
        80,
    ));
    assert!(output.is_empty());
}

#[test]
fn command_process_presentation_distinguishes_exit_from_signal() {
    let mut output = Vec::new();
    append_command_process_presentation(
        &mut output,
        Styles::default(),
        CommandProcessOutcome::Exited { code: 7 },
        80,
    );
    append_command_process_presentation(
        &mut output,
        Styles::default(),
        CommandProcessOutcome::Signaled { signal: 9 },
        80,
    );
    assert!(output.windows(11).any(|part| part == b"exit code 7"));
    assert!(output.windows(8).any(|part| part == b"signal 9"));
}

#[test]
fn row_walker_repeats_a_soft_wrap_prefix() {
    let mut walker = ProjectionRowWalker::<fn() -> bool>::init_window(8, 0, u16::MAX, None);
    assert!(
        walker
            .append_with_soft_wrap_prefix("│ alpha beta\n".as_bytes(), "│ ".as_bytes())
            .expect("walk")
    );
    assert_eq!(walker.into_bytes(), "│ alpha │ beta\n".as_bytes());
}

#[test]
fn projection_builder_flushes_static_bytes_at_each_boundary() {
    let styles = Styles {
        dim_style: b"<dim>",
        ..Styles::default()
    };
    let mut builder = ProjectionBuilder::new(styles, 80);
    builder.static_output().extend_from_slice(b"before\n");
    builder.mark_entry(7);
    builder.static_output().extend_from_slice(b"entry\n");
    builder.mark_anchor();
    let stored = StoredResult::unavailable_placeholder();
    builder.append_stored_result(stored.clone());
    let projection = builder.finish();

    assert_eq!(projection.styles.borrowed().dim_style, b"<dim>");
    assert_eq!(
        projection.segments,
        vec![
            Segment::Static(b"before\n".to_vec()),
            Segment::Static(b"entry\n".to_vec()),
            Segment::StoredResult(stored),
        ]
    );
    assert_eq!(
        projection.item_boundaries,
        vec![ItemBoundary {
            entry_id: 7,
            segment_index: 1
        }]
    );
    assert_eq!(projection.anchor_segment_index, Some(2));
}

#[test]
fn stored_result_range_removes_only_a_complete_content_envelope() {
    let body = b"<path>README.md</path>\r\n<content>\nfirst\nsecond\n</content>";
    let range = stored_result_presentation_range(body, StoredResultKind::ToolResult);
    assert_eq!(&body[range.start..range.end], b"first\nsecond");

    let incomplete = b"<content>\nfirst";
    let range = stored_result_presentation_range(incomplete, StoredResultKind::ToolResult);
    assert_eq!(
        range,
        StoredResultRange {
            start: 0,
            end: incomplete.len()
        }
    );
    assert_eq!(content_envelope_start(b"plain"), None);
}

#[test]
fn missing_stored_result_uses_terminal_safe_preview_and_notice() {
    let styles = Styles::default();
    let mut stored = StoredResult::unavailable_placeholder();
    stored.preview = Some("<content>\none\x1b[2J\ntwo\n</content>".to_owned());
    stored.line_prefix = "│  ".as_bytes().to_vec();
    let fallback = stored_result_fallback_bytes(&stored, styles);

    assert!(fallback.windows(3).any(|part| part == b"one"));
    assert!(fallback.windows(4).any(|part| part == b"\\x1b"));
    assert!(!fallback.windows(4).any(|part| part == b"\x1b[2J"));
    assert!(
        fallback
            .windows(b"Full saved result unavailable.".len())
            .any(|part| part == b"Full saved result unavailable.")
    );
}

#[test]
fn review_fallback_emits_three_lines_and_exact_remainder() {
    let fallback = review_fallback_lines(b"one\ntwo\nthree\nfour\nfive", Styles::default(), 80);
    assert!(fallback.windows(3).any(|part| part == b"one"));
    assert!(fallback.windows(5).any(|part| part == b"three"));
    assert!(!fallback.windows(4).any(|part| part == b"four"));
    assert!(
        fallback
            .windows(b"2 more lines".len())
            .any(|part| part == b"2 more lines")
    );
}

#[test]
fn full_tool_output_keeps_wrapped_rails_primary() {
    let styles = Styles {
        reset_style: b"<reset>",
        dim_style: b"<dim>",
        ..Styles::default()
    };
    let mut output = Vec::new();
    append_terminal_safe_tool_output(&mut output, styles, b"alpha beta gamma delta", 16);
    assert_eq!(
        output,
        b"<reset>\xe2\x94\x82<dim>  alpha beta<reset>\n<reset>\xe2\x94\x82<dim>  gamma delta<reset>\n"
    );
}

#[test]
fn review_terminal_safe_output_reports_bytes_and_exact_remainder() {
    let mut output = Vec::new();
    assert!(append_review_terminal_safe(
        &mut output,
        b"one\ntwo\nthree\nfour\nfive",
        Styles::default(),
        80,
    ));
    assert!(output.windows(8).any(|part| part == b"5 lines "));
    assert!(output.windows(5).any(|part| part == b"three"));
    assert!(!output.windows(4).any(|part| part == b"four"));
    assert!(
        output
            .windows(b"2 more lines".len())
            .any(|part| part == b"2 more lines")
    );
}

#[test]
fn argument_visibility_matches_values_inside_styled_headings() {
    let styled = TranscriptEntry::RawBytes {
        id: 1,
        inline_hidden: false,
        created_at_ms: 0,
        bytes: "● Ran\x1b[0m \x1b[38;5;245mprintf \x1b[38;5;250m'hello world'\x1b[39m\x1b[38;5;245m\x1b[0m"
            .as_bytes()
            .to_vec(),
        class: RawEntryClass::ToolStatus,
        lifecycle_pinned: false,
    };
    let entries = [styled];
    assert!(argument_visible_in_tool_heading(
        &entries,
        1,
        "printf 'hello world'",
        80,
    ));
    assert!(argument_visible_in_tool_heading(&entries, 1, "Ran", 80));
    assert!(!argument_visible_in_tool_heading(&entries, 1, "missing", 80));

    let empty_sgr = [TranscriptEntry::RawBytes {
        id: 2,
        inline_hidden: false,
        created_at_ms: 0,
        bytes: b"\x1b[38;5;245m".to_vec(),
        class: RawEntryClass::ToolStatus,
        lifecycle_pinned: false,
    }];
    assert!(!argument_visible_in_tool_heading(&empty_sgr, 2, "x", 80));
}

#[test]
fn semantic_arguments_omit_values_visible_in_the_heading() {
    let entries = [TranscriptEntry::RawBytes {
        id: 1,
        inline_hidden: false,
        created_at_ms: 0,
        bytes: b"\xe2\x97\x8f Ran printf visible".to_vec(),
        class: RawEntryClass::ToolStatus,
        lifecycle_pinned: false,
    }];
    let mut command = detail(1, "terminal");
    command.captured_command = true;
    command.arguments_json = Some(r#"{"action":"exec","command":"printf visible","profile":"clean"}"#.to_owned());

    let output = render_full_semantic_arguments(&entries, &command, Styles::default(), 80);
    assert!(!output.windows(6).any(|part| part == b"action"));
    assert!(!output.windows(7).any(|part| part == b"command"));
    assert!(output.windows(7).any(|part| part == b"profile"));
    assert!(output.windows(5).any(|part| part == b"clean"));
}

#[test]
fn marked_diff_content_requires_a_matching_complete_envelope() {
    let wrapped = trogonai_harness_text::diff::wrap_with_markers(
        trogonai_harness_text::diff::DiffBlockId::new(7),
        b"diff body\n",
    );
    assert_eq!(marked_diff_content(&wrapped), Some(&b"diff body\n"[..]));
    assert_eq!(marked_diff_content(b"plain"), None);
}

#[test]
fn paged_reader_cursor_finds_needles_across_page_boundaries() {
    let mut reader = StoredResultReader::InMemory(b"alpha-beta-gamma".to_vec());
    let mut cursor = PagedReaderCursor::new(&mut reader);

    assert_eq!(
        block_on(cursor.find_from::<fn() -> bool>(0, b"beta", None)).unwrap(),
        Some(6)
    );
    assert!(block_on(cursor.starts_with_at(11, b"gamma")).unwrap());
    assert_eq!(block_on(cursor.byte_at(5)).unwrap(), b'-');
}

#[test]
fn command_result_ranges_validate_and_page_each_stream() {
    let bytes = b"exit_code=0\n<stdout>\nalpha\n</stdout>\n<stderr>\nbeta\n</stderr>\n";
    let mut reader = StoredResultReader::InMemory(bytes.to_vec());
    let ranges = block_on(command_result_body_ranges::<fn() -> bool>(&mut reader, None)).unwrap();
    assert_eq!(ranges.as_slice().len(), 2);
    assert_eq!(&bytes[ranges.as_slice()[0].start..ranges.as_slice()[0].end], b"alpha");
    assert_eq!(&bytes[ranges.as_slice()[1].start..ranges.as_slice()[1].end], b"beta");

    let mut ranged = RangedCommandFrameReader {
        reader,
        ranges,
        range_index: 0,
        offset: 0,
    };
    assert_eq!(
        block_on(ranged.next()).unwrap(),
        Some(CommandFrame {
            stream: Stream::Stdout,
            payload: b"alpha".to_vec()
        })
    );
    assert_eq!(
        block_on(ranged.next()).unwrap(),
        Some(CommandFrame {
            stream: Stream::Stderr,
            payload: b"beta".to_vec()
        })
    );
    assert_eq!(block_on(ranged.next()).unwrap(), None);
}

#[test]
fn command_result_ranges_reject_trailing_or_invalid_envelopes() {
    for bytes in [
        b"timeout=true\n(no output)\n".as_slice(),
        b"exit_code=0\n(no output)\ntrailing".as_slice(),
        b"exit_code=0\n<stdout>\nmissing close".as_slice(),
    ] {
        let mut reader = StoredResultReader::InMemory(bytes.to_vec());
        assert!(matches!(
            block_on(command_result_body_ranges::<fn() -> bool>(&mut reader, None)),
            Err(StoredResultReadError::InvalidCommandResultEnvelope)
        ));
    }
}

#[test]
fn paged_command_records_match_shared_wrapping_geometry() {
    let mut text = vec![b'x'; COMMAND_RECORD_EXACT_BYTES + 1];
    text[..11].copy_from_slice(b"aa\tbbbbbbbb");
    let styles = Styles::default();

    for columns in [1, 2, 5, 10, 16, 80] {
        let expected = render_command_output_record_with_primary_gutter(styles, &text, columns);
        let mut walker = ProjectionRowWalker::<fn() -> bool>::init_window(columns, 0, u16::MAX, None);
        let mut projector = PagedLiteralCommandRecord::new(&mut walker, styles);
        projector.append(&text).unwrap();
        projector.finish().unwrap();
        let actual = walker.into_bytes();
        assert_eq!(actual, expected, "columns={columns}");
    }
}

fn ranged_byte_reader(bytes: &[u8], ranges: &[CommandBodyRange]) -> CommandByteReader<'static, fn() -> bool> {
    let source = CommandFrameReader::Ranged(RangedCommandFrameReader {
        reader: StoredResultReader::InMemory(bytes.to_vec()),
        ranges: CommandBodyRanges { items: ranges.to_vec() },
        range_index: 0,
        offset: 0,
    });
    CommandByteReader::new(source, None)
}

#[test]
fn command_byte_and_record_order_readers_preserve_stream_order() {
    let bytes = b"stdoutstderr";
    let ranges = [
        CommandBodyRange {
            stream: Stream::Stdout,
            start: 0,
            end: 6,
        },
        CommandBodyRange {
            stream: Stream::Stderr,
            start: 6,
            end: bytes.len(),
        },
    ];
    let mut byte_reader = ranged_byte_reader(bytes, &ranges);
    assert_eq!(
        block_on(byte_reader.next()).unwrap(),
        Some(TaggedCommandByte {
            stream: Stream::Stdout,
            byte: b's'
        })
    );

    let mut order = RecordOrderReader::new(ranged_byte_reader(bytes, &ranges));
    assert_eq!(block_on(order.next_record()).unwrap(), Some(Stream::Stdout));
    assert_eq!(block_on(order.next_record()).unwrap(), Some(Stream::Stderr));
    assert_eq!(block_on(order.next_record()).unwrap(), None);
}

#[test]
fn stream_generation_reader_tracks_carriage_return_rewrites() {
    let bytes = b"working\rfinished\n";
    let ranges = [CommandBodyRange {
        stream: Stream::Stdout,
        start: 0,
        end: bytes.len(),
    }];
    let mut generations = StreamGenerationReader::new(Stream::Stdout, ranged_byte_reader(bytes, &ranges));
    assert_eq!(
        block_on(generations.next_record()).unwrap(),
        Some(RecordGeneration {
            final_generation: 1,
            valid: true
        })
    );
    assert_eq!(block_on(generations.next_record()).unwrap(), None);
}

#[test]
fn stored_result_source_stream_pages_only_the_selected_range() {
    let bytes = b"skipalpha\x1b[2J\nbetaskip";
    let reader = StoredResultReader::InMemory(bytes.to_vec());
    let mut source = StoredResultSourceStream::new(reader, StoredResultRange { start: 4, end: 18 }, b"  ");
    let mut output = Vec::new();
    while source.has_more() {
        let page = block_on(source.read_next_page()).unwrap();
        source.append_page(&mut output, &page);
    }
    source.append_tail(&mut output);

    assert!(output.starts_with(b"  alpha"));
    assert!(output.windows(4).any(|part| part == b"\\x1b"));
    assert!(!output.windows(4).any(|part| part == b"\x1b[2J"));
    assert!(output.ends_with(b"beta"));
}
