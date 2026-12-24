//! Cleared presentation rows remain absent while canonical history stays intact.

#![allow(clippy::expect_used)]

use trogonai_harness_render::retired_settings::PresentationMode;
use trogonai_harness_render::source_preparation::{self, TranscriptPreparationState};
use trogonai_harness_render::tool_group_projection::{self, ProjectionAction, SummaryStyle};
use trogonai_harness_render::transcript_blocks::{
    self, EntryRenderAction, FullDetailAppend, FullPresentationSink, RawEntryClass, Styles, ToolDetailRecord,
    TranscriptBlockKind, TranscriptEntry,
};
use trogonai_harness_render::transcript_runtime::TranscriptRuntime;
use trogonai_harness_types::{
    FinishedTool, StartedTool, StepId, ToolActivityKind, ToolCallId, ToolLifecycleEvent, ToolLifecycleId, ToolName,
    ToolOutcome, ToolOutcomeKind, ToolPresentationGroupId, TurnId,
};

fn status(id: u32, hidden: bool, bytes: &str) -> TranscriptEntry {
    TranscriptEntry::RawBytes {
        id,
        created_at_ms: 0,
        inline_hidden: hidden,
        bytes: bytes.as_bytes().to_vec(),
        class: RawEntryClass::ToolStatus,
        lifecycle_pinned: false,
    }
}

fn detail(id: u32, name: &str, kind: ToolActivityKind) -> ToolDetailRecord {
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

fn compact(
    entries: &[TranscriptEntry],
    details: &[ToolDetailRecord],
    mode: PresentationMode,
) -> (tool_group_projection::Projection, String) {
    let projection =
        tool_group_projection::build_styled(entries, details, 120, SummaryStyle::default(), Styles::default());
    let actions: Vec<_> = projection
        .entry_actions
        .iter()
        .map(|action| match action {
            ProjectionAction::Keep => EntryRenderAction::Keep,
            ProjectionAction::Hide => EntryRenderAction::Hide,
            ProjectionAction::Override {
                kind,
                bytes,
                line_provenance,
            } => EntryRenderAction::Override {
                kind: *kind,
                bytes,
                line_provenance,
            },
        })
        .collect();
    let output =
        transcript_blocks::render_entries_with_projection_to_bytes(entries, 120, Styles::default(), &actions, mode);
    (projection, String::from_utf8(output).expect("fixture output is text"))
}

#[test]
fn cleared_hidden_commands_do_not_anchor_or_contribute_to_visible_groups() {
    for hidden_first in [false, true] {
        for shared_identity in [false, true] {
            let entries = if hidden_first {
                [
                    status(1, true, "- run_command: old command\n"),
                    status(2, false, "- read_file: visible read\n"),
                ]
            } else {
                [
                    status(1, false, "- read_file: visible read\n"),
                    status(2, true, "- run_command: old command\n"),
                ]
            };
            let mut details = if hidden_first {
                [
                    detail(1, "run_command", ToolActivityKind::Command),
                    detail(2, "read_file", ToolActivityKind::Read),
                ]
            } else {
                [
                    detail(1, "read_file", ToolActivityKind::Read),
                    detail(2, "run_command", ToolActivityKind::Command),
                ]
            };
            if shared_identity {
                let group = ToolPresentationGroupId::new(TurnId::new(4), StepId::new(2));
                for record in &mut details {
                    record.presentation_group_id = Some(group);
                }
            }
            for mode in [PresentationMode::Minimal, PresentationMode::Legacy] {
                let original = entries.clone();
                let (projection, output) = compact(&entries, &details, mode);
                assert!(output.contains("1 tool call"), "{output}");
                assert!(output.contains("1 read"), "{output}");
                assert!(!output.contains("command"), "{output}");
                let hidden_index = usize::from(!hidden_first);
                assert!(!matches!(
                    projection.entry_actions[hidden_index],
                    ProjectionAction::Override { .. }
                ));
                assert_eq!(entries, original, "projection preserves canonical source rows");
            }
        }
    }
}

#[test]
fn all_hidden_statuses_never_receive_a_group_override() {
    let entries = [status(1, true, "old command"), status(2, true, "old read")];
    let details = [
        detail(1, "run_command", ToolActivityKind::Command),
        detail(2, "read_file", ToolActivityKind::Read),
    ];
    let (projection, output) = compact(&entries, &details, PresentationMode::Minimal);
    assert!(output.is_empty(), "{output}");
    assert!(
        projection
            .entry_actions
            .iter()
            .all(|action| !matches!(action, ProjectionAction::Override { .. }))
    );
}

struct CanonicalHistory;

impl FullPresentationSink for CanonicalHistory {
    fn skip_entry(&self, _: &TranscriptEntry, _: usize) -> bool {
        false
    }
    fn override_entry(&mut self, _: &TranscriptEntry) -> Option<(TranscriptBlockKind, Vec<u8>)> {
        None
    }
    fn before_entry(&mut self, _: u32, _: &mut Vec<u8>) {}
    fn append_detail(&mut self, _: u32, _: &mut Vec<u8>) -> FullDetailAppend {
        FullDetailAppend::default()
    }
}

#[test]
fn full_history_retains_statuses_hidden_from_compact_presentation() {
    let entries = [
        status(1, true, "- run_command: old command\n"),
        status(2, false, "- read_file: visible read\n"),
    ];
    let details = [
        detail(1, "run_command", ToolActivityKind::Command),
        detail(2, "read_file", ToolActivityKind::Read),
    ];
    let (_, compact_output) = compact(&entries, &details, PresentationMode::Minimal);
    assert!(!compact_output.contains("command"), "{compact_output}");
    let mut output = Vec::new();
    transcript_blocks::render_entries_for_full_presentation_interruptible::<fn() -> bool>(
        &entries,
        120,
        Styles::default(),
        &mut CanonicalHistory,
        &mut output,
        None,
    )
    .expect("full history renders");
    let output = String::from_utf8(output).expect("text history");
    assert!(output.contains("old command"), "{output}");
    assert!(output.contains("visible read"), "{output}");
}

#[test]
fn lifecycle_projection_omits_cleared_statuses_while_full_groups_keep_them() {
    for shared_group in [false, true] {
        let mut runtime = TranscriptRuntime::default();
        let group = shared_group.then_some(ToolPresentationGroupId::new(TurnId::new(7), StepId::new(3)));
        for (call, name, kind) in [
            ("old", "run_command", ToolActivityKind::Command),
            ("new", "read_file", ToolActivityKind::Read),
        ] {
            let id = ToolLifecycleId::new(TurnId::new(7), ToolCallId::new(call).expect("valid call"));
            runtime
                .apply_tool_lifecycle(ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
                    id: id.clone(),
                    presentation_group: group,
                    reconciles: None,
                    tool_name: ToolName::new(name).expect("valid tool"),
                    activity_kind: kind,
                    arguments_json: None,
                    place_after_current_transcript: false,
                    resolved_display_target: None,
                }))
                .expect("tool starts");
            runtime
                .apply_tool_lifecycle(ToolLifecycleEvent::Terminal(FinishedTool {
                    id,
                    outcome: ToolOutcome::new(ToolOutcomeKind::Completed, name),
                    result: None,
                    result_memory: None,
                    command_artifact_handle: None,
                }))
                .expect("tool finishes");
            if call == "old" {
                runtime.store.command.entries.update_all(TranscriptEntry::hide_inline);
            }
        }
        runtime.store.presentation_mode = PresentationMode::Minimal;
        let retained = runtime.entries().to_vec();
        let output =
            String::from_utf8(source_preparation::render_compact_transcript_bytes(&runtime)).expect("text projection");
        assert!(output.contains("1 read"), "{output}");
        assert!(!output.contains("command"), "{output}");
        assert_eq!(runtime.entries(), retained);
        let expanded = tool_group_projection::build_expanded_relationships_interruptible::<fn() -> bool>(
            runtime.entries(),
            runtime.tool_details(),
            None,
        )
        .expect("full history relationships");
        let expanded_bytes: Vec<_> = expanded
            .entry_actions
            .iter()
            .flat_map(|action| match action {
                ProjectionAction::Override { bytes, .. } => bytes.clone(),
                _ => Vec::new(),
            })
            .collect();
        assert!(
            String::from_utf8(expanded_bytes)
                .expect("text expanded groups")
                .contains("command")
        );
    }
}
