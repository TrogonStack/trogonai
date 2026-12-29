use trogonai_harness_render::transcript_blocks::TranscriptEntry;
use trogonai_harness_text::diff::{PreviewPath, PreviewSummary};
use trogonai_harness_types::{
    FinishedTool, NoticeTone, RouteRecoveryKind, StartedTool, StepId, TokenCount, ToolCallId, ToolName, ToolOutcome,
};

use super::*;

const SECRET: &str = "API_KEY=abcdefghijklmnop";

fn turn() -> TurnId {
    TurnId::new(1)
}

fn started() -> Rendering {
    let mut rendering = Rendering::default();
    rendering.initialize(40, 100, "test").expect("rendering");
    rendering.begin_turn(turn(), UnixMillis::new(1_000));
    rendering
}

fn id(call: &str) -> ToolLifecycleId {
    ToolLifecycleId::new(turn(), ToolCallId::new(call).expect("call"))
}

fn start(call: &str, activity_kind: ToolActivityKind) -> ToolLifecycleEvent {
    ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
        id: id(call),
        presentation_group: None,
        reconciles: None,
        tool_name: ToolName::new("workspace_execute").expect("tool"),
        activity_kind,
        arguments_json: Some(r#"{"command":"ls"}"#.to_owned()),
        place_after_current_transcript: false,
        resolved_display_target: None,
    })
}

fn finish(call: &str, kind: ToolOutcomeKind, summary: &str, result: &str) -> ToolLifecycleEvent {
    ToolLifecycleEvent::Terminal(FinishedTool {
        id: id(call),
        outcome: ToolOutcome::new(kind, summary),
        result: Some(result.to_owned()),
        result_memory: None,
        command_artifact_handle: None,
    })
}

fn shown(rendering: &mut Rendering) -> String {
    let bytes = rendering.transcript.prepare_transcript_source(None).bytes;
    String::from_utf8_lossy(&strip_terminal_controls(&bytes)).into_owned()
}

fn notices(rendering: &Rendering) -> Vec<(String, String, NoticeVisibility)> {
    rendering
        .transcript
        .entries()
        .iter()
        .filter_map(|entry| match entry {
            TranscriptEntry::SemanticNotice {
                topic,
                body,
                visibility,
                ..
            } => Some((topic.clone(), body.clone(), *visibility)),
            _ => None,
        })
        .collect()
}

fn footer(rendering: &Rendering) -> RenderContext<'static> {
    rendering.with_status(&RenderContext::default())
}

#[test]
fn a_command_that_ran_shows_its_redacted_output_under_its_row() {
    let mut rendering = started();
    rendering
        .apply_tool_lifecycle(start("one", ToolActivityKind::Command), false, false)
        .expect("start");
    rendering
        .apply_tool_lifecycle(
            finish(
                "one",
                ToolOutcomeKind::Completed,
                "Completed",
                &format!("listing-output\u{1b}[2J\n{SECRET}\n[exit code: 0]"),
            ),
            true,
            false,
        )
        .expect("finish");

    let text = shown(&mut rendering);
    let row = text.find("Completed").expect("row");
    let output = text.find("listing-output").expect("output");
    assert!(row < output, "{text}");
    assert!(!text.contains("abcdefghijklmnop"), "{text}");
    assert_eq!(rendering.transcript.open_command_output_lifecycle_id(), None);
    let blocks = &rendering.transcript.store.command.command_output_blocks;
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].lifecycle_id, Some(id("one")));
    assert!(
        rendering
            .transcript
            .store
            .command
            .tool_details
            .iter()
            .any(|detail| detail.command_output_entry_id.is_some())
    );
}

#[test]
fn no_output_is_drawn_for_calls_that_did_not_run_or_were_cancelled() {
    let mut rendering = started();
    for (call, kind, ran, cancelled) in [
        ("refused", ToolOutcomeKind::Failed, false, false),
        ("denied", ToolOutcomeKind::Denied, true, false),
        ("stopped", ToolOutcomeKind::Completed, true, true),
    ] {
        rendering
            .apply_tool_lifecycle(start(call, ToolActivityKind::Command), false, false)
            .expect("start");
        rendering
            .apply_tool_lifecycle(finish(call, kind, "Ended", "hidden-output"), ran, cancelled)
            .expect("finish");
    }
    assert!(rendering.transcript.store.command.command_output_blocks.is_empty());
}

#[test]
fn tool_rows_keep_styling_and_lose_secrets() {
    let styled = "Wrote a.txt \u{1b}[38;5;252m+2\u{1b}[0m";
    assert_eq!(redacted_styled(styled), styled);

    let split = redacted_styled("API_\u{1b}[1mKEY=abcdefghijklmnop");
    assert!(!split.contains("abcdefghijklmnop"), "{split}");
    assert!(!redacted_styled("clear\u{1b}[2J").contains('\u{1b}'));

    let mut rendering = started();
    rendering
        .apply_tool_lifecycle(start("one", ToolActivityKind::Read), false, false)
        .expect("start");
    rendering
        .apply_tool_lifecycle(
            ToolLifecycleEvent::Progress {
                id: id("one"),
                text: format!("Reading {SECRET}"),
            },
            false,
            false,
        )
        .expect("progress");
    assert!(!shown(&mut rendering).contains("abcdefghijklmnop"));
    rendering
        .apply_tool_lifecycle(finish("one", ToolOutcomeKind::Completed, "Read", SECRET), false, false)
        .expect("finish");
    let detail = &rendering.transcript.store.command.tool_details[0];
    assert_eq!(detail.result.as_deref(), Some("API_KEY=[redacted]"));
}

#[test]
fn a_committed_change_is_drawn_as_a_redacted_diff() {
    let preview = FileChangePreview::new(
        PreviewPath::new("note.txt".to_owned(), 0, false).expect("path"),
        vec![
            PreviewRow::Deletion {
                old_line: Some(1),
                text: "before-change".to_owned(),
            },
            PreviewRow::Addition {
                new_line: Some(1),
                text: SECRET.to_owned(),
            },
        ],
        PreviewSummary {
            additions: 1,
            deletions: 1,
            truncated: false,
        },
    )
    .expect("preview");
    let diff = change_diff(&preview).expect("diff");
    assert_eq!((diff.additions, diff.deletions), (1, 1));

    let mut rendering = started();
    rendering.show_diff(&diff);

    let text = shown(&mut rendering);
    assert!(text.contains("before-change"), "{text}");
    assert!(!text.contains("abcdefghijklmnop"), "{text}");
    assert!(rendering.transcript.entries().iter().any(|entry| matches!(
        entry,
        TranscriptEntry::RawBytes {
            class: RawEntryClass::DiffBlock,
            ..
        }
    )));
}

#[test]
fn the_footer_reports_progress_queue_and_recovery() {
    let mut rendering = started();
    rendering.advance_phase(TurnPhaseUpdate {
        turn_id: turn(),
        step_id: StepId::new(1),
        phase: TurnPhase::Generating,
    });
    rendering.advance_phase(TurnPhaseUpdate {
        turn_id: TurnId::new(2),
        step_id: StepId::new(9),
        phase: TurnPhase::Running,
    });
    let tokens = TurnTokens {
        input: TokenCount::Exact(10),
        output: TokenCount::Exact(5),
    };
    rendering.advance_tokens(tokens);
    rendering.tick(UnixMillis::new(2_000), Duration::from_secs(1), 2, false);

    let context = footer(&rendering);
    assert!(context.stream.active);
    assert_eq!(context.stream.phase, TurnPhase::Generating);
    assert_eq!(context.stream.token_progress, tokens);
    assert_eq!(context.queued_count, 2);
    assert_eq!(context.now_ms, 2_000);

    let status = RouteRecoveryStatus::new(RouteRecoveryKind::ContentFilter { diagnostic: None });
    rendering.show_recovery(status.clone(), UnixMillis::new(2_000));
    assert!(matches!(
        footer(&rendering).activity,
        ActivityProjection::TurnThinking { .. }
    ));

    rendering.end_turn(false);
    let context = footer(&rendering);
    assert!(!context.stream.active);
    assert_eq!(context.activity, ActivityProjection::None);
    assert_eq!(context.queued_count, 2);
    let kept = notices(&rendering);
    assert_eq!(
        kept[0],
        ("provider".to_owned(), status.label(), NoticeVisibility::CompactAndFull)
    );
    assert_eq!(kept[1].0, "recovery");
    assert_eq!(kept[1].2, NoticeVisibility::FullOnly);
}

#[test]
fn waiting_on_a_person_does_not_count_against_the_turn() {
    let mut rendering = started();
    rendering.tick(UnixMillis::new(2_000), Duration::ZERO, 0, true);
    rendering.tick(UnixMillis::new(5_000), Duration::ZERO, 0, false);
    assert_eq!(footer(&rendering).stream.timing.started, Some(UnixMillis::new(4_000)));
}

#[test]
fn details_and_summary_follow_the_answer_and_are_bounded() {
    let mut rendering = started();
    for index in 0..MAX_HELD_DETAILS + 3 {
        rendering.hold_detail(SemanticNotice::new(
            "network",
            NoticeTone::Neutral,
            format!("call {index}"),
        ));
    }
    rendering.show_summary(TurnSummary::default());
    rendering.transcript.stream_assistant_chunk(b"answer");
    assert!(notices(&rendering).is_empty());

    rendering.end_turn(false);

    let kept = notices(&rendering);
    assert_eq!(kept.len(), MAX_HELD_DETAILS);
    assert_eq!(kept[0].1, "call 3");
    assert!(matches!(
        rendering.transcript.entries().last(),
        Some(TranscriptEntry::RawBytes {
            class: RawEntryClass::TurnSummary,
            ..
        })
    ));
}

#[test]
fn a_cancelled_turn_leaves_no_held_records() {
    let mut rendering = started();
    rendering.hold_detail(SemanticNotice::new("network", NoticeTone::Neutral, "call"));
    rendering.show_summary(TurnSummary::default());
    let before = rendering.transcript.entries().len();

    rendering.end_turn(true);

    assert_eq!(rendering.transcript.entries().len(), before);
    assert!(!footer(&rendering).stream.active);
}

#[test]
fn notices_are_bounded_and_escaped() {
    let mut rendering = started();
    rendering.show_notice(SemanticNotice::new(
        "topic\nline",
        NoticeTone::Warning,
        format!("{SECRET}\u{7}\n{}", "x".repeat(MAX_NOTICE_BYTES * 2)),
    ));
    let (topic, body, _) = notices(&rendering).remove(0);
    assert_eq!(topic, "topic line");
    assert!(body.len() <= MAX_NOTICE_BYTES);
    assert!(body.contains('\n'));
    assert!(!body.contains('\u{7}'));
    assert!(!body.contains("abcdefghijklmnop"));
}
