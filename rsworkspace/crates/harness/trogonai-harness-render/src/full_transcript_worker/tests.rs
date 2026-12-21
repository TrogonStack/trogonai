use super::*;
use crate::command_output_runtime::CommandOutputLine;
use crate::full_transcript_page::{Anchor, Request};
use crate::full_transcript_screen::ProjectionItemRow;
use crate::transcript_blocks::{RawEntryClass, TranscriptEntry};
use trogonai_harness_types::{ToolCallId, TurnId};

#[test]
fn prepared_window_always_covers_one_complete_visible_viewport() {
    let request = prepared_window_request(
        Request {
            content_revision: 1,
            cols: 80,
            anchor: Anchor::Tail,
        },
        1_000,
        780,
        220,
    );
    assert_eq!(request.row_count, 220);
    assert!(request.start_row <= request.target_offset);
    assert!(u32::from(request.row_count) >= request.target_offset.saturating_sub(request.start_row) + 220);
}

#[test]
fn source_full_diff_resolver_finds_marker_and_lifecycle_coverage() {
    let mut source = Source {
        request: Request {
            content_revision: 1,
            cols: 80,
            anchor: Anchor::Tail,
        },
        range: SourceRange { start: 0, end: 1 },
        entries: Vec::new(),
        details: Vec::new(),
        command_blocks: Vec::new(),
        full_diffs: Vec::new(),
        full_diff_lifecycles: Vec::new(),
        styles: Styles::default(),
        capability: None,
        presentation: transcript::State::default(),
        visible_rows: 1,
    };
    assert!(source.full_diff_resolver().is_none());

    source.append_full_diff(7, b"full diff bytes");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("t-read").expect("call id"));
    source.append_full_diff_lifecycle(lifecycle_id.clone());

    let resolver = source
        .full_diff_resolver()
        .expect("resolver should exist once diff state is retained");
    assert_eq!(resolver.full_for_marker(7), Some(&b"full diff bytes"[..]));
    assert!(resolver.has_full_for_lifecycle(&lifecycle_id));
    assert_eq!(resolver.full_for_marker(8), None);
}

#[test]
fn source_select_visual_offset_uses_presentation_state() {
    let source = Source {
        request: Request {
            content_revision: 1,
            cols: 80,
            anchor: Anchor::Tail,
        },
        range: SourceRange { start: 0, end: 1 },
        entries: Vec::new(),
        details: Vec::new(),
        command_blocks: Vec::new(),
        full_diffs: Vec::new(),
        full_diff_lifecycles: Vec::new(),
        styles: Styles::default(),
        capability: None,
        presentation: transcript::State::default(),
        visible_rows: 4,
    };
    let measurement = ProjectionMeasurement {
        total_rows: 20,
        anchor_row: None,
        item_rows: vec![
            ProjectionItemRow { entry_id: 1, row: 0 },
            ProjectionItemRow { entry_id: 2, row: 10 },
        ],
    };

    assert_eq!(source.select_visual_offset(&measurement), 16);
}

#[test]
fn take_installed_source_moves_details_and_capability() {
    let mut source = Source {
        request: Request {
            content_revision: 2,
            cols: 100,
            anchor: Anchor::EntryIndex(3),
        },
        range: SourceRange { start: 1, end: 5 },
        entries: Vec::new(),
        details: vec![ToolDetailRecord {
            entry_id: 1,
            created_at_ms: 0,
            tool_name: "read_file".to_owned(),
            captured_command: false,
            activity_kind: None,
            arguments_json: None,
            result: Some("preview".to_owned()),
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
        }],
        command_blocks: Vec::new(),
        full_diffs: Vec::new(),
        full_diff_lifecycles: Vec::new(),
        styles: Styles::default(),
        capability: None,
        presentation: transcript::State::default(),
        visible_rows: 1,
    };

    let installed = source.take_installed_source();
    assert!(source.details.is_empty());
    assert!(source.capability.is_none());
    assert_eq!(installed.request.content_revision, 2);
    assert_eq!(installed.range.start, 1);
    assert_eq!(installed.details.len(), 1);
    assert_eq!(installed.details[0].result.as_deref(), Some("preview"));
}

#[test]
fn window_load_prepares_one_indexed_viewport_window() {
    let mut projection = Projection::default();
    projection.push_static(b"alpha\nbeta\n");
    let request = prepared_window_request(
        Request {
            content_revision: 1,
            cols: 10,
            anchor: Anchor::Tail,
        },
        2,
        0,
        1,
    );
    let mut load = WindowLoad::default();
    load.schedule(request, Arc::new(Mutex::new(projection)), None)
        .expect("schedule window worker");
    assert!(load.busy());
    assert!(load.has_target(0));

    let mut task = loop {
        if let Some(task) = load.take_completed() {
            break task;
        }
        std::thread::yield_now();
    };
    let mut window = task
        .take_prepared_window()
        .expect("window worker should retain prepared bytes");
    assert_eq!(window.start_row, request.start_row);
    assert_eq!(window.target_offset, request.target_offset);
    assert!(!window.source.bytes.is_empty());
    window.source.ensure_line_index();
    assert!(!window.source.transcript_visual_row_offsets.is_empty());
}

#[test]
fn window_load_rejects_a_second_schedule_while_busy() {
    let projection = Arc::new(Mutex::new(Projection::default()));
    let request = prepared_window_request(
        Request {
            content_revision: 1,
            cols: 80,
            anchor: Anchor::Tail,
        },
        1,
        0,
        1,
    );
    let mut load = WindowLoad::default();
    load.schedule(request, Arc::clone(&projection), None)
        .expect("first schedule");
    assert_eq!(
        load.schedule(request, projection, None),
        Err(FullTranscriptWindowWorkerError::Busy)
    );
    while load.take_completed().is_none() {
        std::thread::yield_now();
    }
}

#[test]
fn page_load_builds_projection_and_prepared_window() {
    let source = Source {
        request: Request {
            content_revision: 1,
            cols: 10,
            anchor: Anchor::Tail,
        },
        range: SourceRange { start: 0, end: 1 },
        entries: vec![TranscriptEntry::RawBytes {
            id: 1,
            created_at_ms: 0,
            bytes: b"alpha\nbeta\n".to_vec(),
            class: RawEntryClass::ToolStatus,
            lifecycle_pinned: false,
            inline_hidden: false,
        }],
        details: Vec::new(),
        command_blocks: Vec::new(),
        full_diffs: Vec::new(),
        full_diff_lifecycles: Vec::new(),
        styles: Styles::default(),
        capability: None,
        presentation: transcript::State::default(),
        visible_rows: 1,
    };
    let mut load = Load::default();
    load.schedule(source).expect("schedule page worker");
    assert!(load.busy());
    assert!(load.has_request(Request {
        content_revision: 1,
        cols: 10,
        anchor: Anchor::Tail,
    }));
    assert!(load.has_compatible_request(Request {
        content_revision: 99,
        cols: 10,
        anchor: Anchor::Tail,
    }));

    let mut task = loop {
        if let Some(task) = load.take_completed() {
            break task;
        }
        std::thread::yield_now();
    };
    let projection = task.take_projection().expect("page worker should retain projection");
    let mut window = task
        .take_prepared_window()
        .expect("page worker should retain prepared window");
    assert!(projection.measurement(10).is_some());
    assert!(!window.source.bytes.is_empty());
    window.source.ensure_line_index();
    assert!(!window.source.transcript_visual_row_offsets.is_empty());
    let _installed = task.take_installed_source();
}

#[test]
fn page_load_rejects_a_second_schedule_while_busy() {
    let make_source = || Source {
        request: Request {
            content_revision: 1,
            cols: 80,
            anchor: Anchor::Tail,
        },
        range: SourceRange { start: 0, end: 1 },
        entries: vec![TranscriptEntry::RawBytes {
            id: 1,
            created_at_ms: 0,
            bytes: b"line\n".to_vec(),
            class: RawEntryClass::ToolStatus,
            lifecycle_pinned: false,
            inline_hidden: false,
        }],
        details: Vec::new(),
        command_blocks: Vec::new(),
        full_diffs: Vec::new(),
        full_diff_lifecycles: Vec::new(),
        styles: Styles::default(),
        capability: None,
        presentation: transcript::State::default(),
        visible_rows: 1,
    };
    let mut load = Load::default();
    load.schedule(make_source()).expect("first schedule");
    assert_eq!(load.schedule(make_source()), Err(FullTranscriptPageWorkerError::Busy));
    while load.take_completed().is_none() {
        std::thread::yield_now();
    }
}

#[test]
fn clone_command_block_for_page_snapshot_is_independent() {
    let mut source = CommandOutputBlock::default();
    source.entry_id = Some(9);
    source.lifecycle_id = Some(ToolLifecycleId::new(
        TurnId::new(1),
        ToolCallId::new("run-1").expect("call id"),
    ));
    source.lines.push(CommandOutputLine {
        text: b"line".to_vec(),
        entry_id: Some(9),
        terminated: true,
        ..CommandOutputLine::default()
    });

    let mut clone = clone_command_block_for_page_snapshot(&source);
    clone.lines[0].text.push(b'!');
    source.lines[0].text[0] = b'X';

    assert_eq!(clone.lines[0].text, b"line!");
    assert_eq!(source.lines[0].text, b"Xine");
}
