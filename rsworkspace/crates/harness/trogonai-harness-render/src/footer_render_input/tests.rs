use std::path::PathBuf;

use trogonai_harness_skills::contract::SkillSource;
use trogonai_harness_skills::menu::SkillMenu;
use trogonai_harness_skills::skill::{Skill, SkillName};
use trogonai_harness_types::{ActivityCounts, TokenCount, ToolActivityKind, TurnPhase, TurnTiming, TurnTokens};

use super::*;

fn activity_count(kind: ToolActivityKind) -> ActivityCounts {
    let mut counts = ActivityCounts::default();
    counts.record(kind);
    counts
}

fn skill(name: &str, description: &str, source: SkillSource) -> Skill {
    Skill::new(
        SkillName::new(name).expect("skill name"),
        description.to_owned(),
        PathBuf::from(format!("/tmp/{name}/SKILL.md")),
        source,
    )
}

fn test_context(stream: StreamState) -> RenderContext<'static> {
    RenderContext {
        stream,
        has_api_key: true,
        model: "gpt-5.1",
        shimmer_pos: 0,
        ..RenderContext::default()
    }
}

fn thinking_label_and_tone(projection: &ActivityProjection) -> (String, Tone) {
    match projection {
        ActivityProjection::TurnThinking { label, tone } => (label.as_str().to_owned(), *tone),
        ActivityProjection::None | ActivityProjection::ToolSlot { .. } => {
            panic!("expected turn thinking projection")
        }
    }
}

#[test]
fn empty_menu_projections_are_inactive_with_no_rows() {
    assert_eq!(
        ModelMenuProjection::default(),
        model_menu_projection(ModelMenuSource::default())
    );
    assert!(!ModelMenuProjection::default().active);
    assert_eq!(ModelMenuProjection::default().filtered_item_count(), 0);
    assert!(!SessionMenuProjection::default().active);
    assert_eq!(SessionMenuProjection::default().filtered_item_count(), 0);
    assert!(!HelpMenuProjection::default().active);
    assert_eq!(HelpMenuProjection::default().filtered_item_count(), 0);
    assert!(!SettingsMenuProjection::default().active);
    assert_eq!(SettingsMenuProjection::default().query, "");
    assert_eq!(SettingsMenuProjection::default().snapshot, Snapshot::default());
    assert!(!AppearanceMenuProjection::default().active);
    assert!(!StatuslineMenuProjection::default().active);
    assert!(!SandboxMenuProjection::default().active);
    assert!(!SandboxMenuProjection::default().os_sandbox_available);
    assert!(!UsageMenuProjection::default().active);
    assert!(UsageMenuProjection::default().snapshot.is_none());
    assert!(!WorkspaceMenuProjection::default().active);
    assert!(WorkspaceMenuProjection::default().entries.is_empty());
    assert!(!SkillsMenuProjection::default().active);
    assert!(SkillsMenuProjection::default().items.is_empty());
}

#[test]
fn skills_menu_projection_mirrors_runtime_menu_state() {
    let skills = [
        skill("managed", "managed desc", SkillSource::GlobalTrogonai),
        skill("workspace", "workspace desc", SkillSource::WorkspaceShared),
    ];
    let mut menu = SkillMenu::new();
    menu.open_focused(&skills, SourceFilter::Workspace, 1);
    menu.set_query("work");

    let projection = SkillsMenuProjection {
        active: menu.is_active(),
        items: &skills,
        source_filter: menu.source_filter(),
        selected_index: menu.selected_index(),
        window_start: menu.window().start(),
        query: menu.query(),
    };

    assert!(projection.active);
    assert_eq!(projection.items.len(), skills.len());
    assert_eq!(projection.source_filter, SourceFilter::Workspace);
    // The Workspace filter matches one skill, so `open_focused` clamps the requested display index 1 down to 0.
    assert_eq!(projection.selected_index, 0);
    assert_eq!(projection.window_start, 0);
    assert_eq!(projection.query, "work");
}

#[test]
fn skills_menu_projection_carries_a_scrolled_selection_over_a_multi_item_filter() {
    let skills = [
        skill("managed", "managed desc", SkillSource::GlobalTrogonai),
        skill("workspace", "workspace desc", SkillSource::WorkspaceShared),
    ];
    let mut menu = SkillMenu::new();
    menu.open_focused(&skills, SourceFilter::All, 1);

    let projection = SkillsMenuProjection {
        active: menu.is_active(),
        items: &skills,
        source_filter: menu.source_filter(),
        selected_index: menu.selected_index(),
        window_start: menu.window().start(),
        query: menu.query(),
    };

    assert!(projection.active);
    assert_eq!(projection.source_filter, SourceFilter::All);
    assert_eq!(projection.selected_index, 1);
}

#[test]
fn model_menu_projection_mirrors_cache_owned_catalog_state() {
    let catalog_state = ModelMenuCatalogState {
        access_level: Some(AccessLevel::PublicOnly),
        source: Some(CredentialSource::AiGatewayApiKey),
        public_only_reason: Some(CatalogPublicOnlyReason::CredentialRefreshFailed),
        private_models_hidden: true,
        failure: Some(ModelMenuFailure {
            category: FailureCategory::Transport,
            retryable: true,
        }),
    };
    let projection = model_menu_projection(ModelMenuSource {
        active: false,
        load_state: ModelMenuLoadState::Failed,
        catalog_state,
        items: &[],
        provider_index: 0,
        selected_index: 0,
        window_start: 0,
        query: "",
        options: None,
    });

    assert_eq!(projection.load_state, ModelMenuLoadState::Failed);
    assert_eq!(projection.catalog_state, catalog_state);
}

#[test]
fn frame_owned_thinking_activity_projects_the_thinking_label() {
    let ctx = test_context(StreamState {
        active: true,
        ..StreamState::default()
    });
    let mut buf = [0_u8; 128];
    let (label, _) = thinking_label_and_tone(&frame_owned_activity_projection(
        &mut buf,
        &TranscriptRuntime::default(),
        &ctx,
        false,
    ));
    assert_eq!(label, "• Thinking");
}

#[test]
fn frame_owned_activity_renders_thinking_elapsed_counter_from_frame_clock() {
    let ctx = test_context(StreamState {
        active: true,
        timing: TurnTiming {
            started: Some(UnixMillis::new(1_000)),
            waiting_since: None,
        },
        ..StreamState::default()
    })
    .with_now_ms(4_200);
    let mut buf = [0_u8; 128];
    let (label, _) = thinking_label_and_tone(&frame_owned_activity_projection(
        &mut buf,
        &TranscriptRuntime::default(),
        &ctx,
        false,
    ));
    assert_eq!(label, "• Thinking (3s)");
}

#[test]
fn frame_owned_activity_keeps_active_tools_out_of_turn_status_row() {
    let ctx = RenderContext {
        stream: StreamState {
            active: true,
            last_activity_kind: Some(ToolActivityKind::Read),
            activity: activity_count(ToolActivityKind::Read),
            ..StreamState::default()
        },
        activity: ActivityProjection::ToolSlot {
            entry: trogonai_harness_output::EntryId::new(123),
            fallback_label: "reading src/main.zig".to_owned(),
            active: true,
            kind: ToolActivityKind::Read,
            thinking_label: None,
        },
        ..test_context(StreamState::default())
    };
    let mut buf = [0_u8; 256];
    let (label, tone) = thinking_label_and_tone(&frame_owned_activity_projection(
        &mut buf,
        &TranscriptRuntime::default(),
        &ctx,
        false,
    ));
    assert_eq!(tone, Tone::Thinking);
    assert_eq!(label, "• Thinking");
}

#[test]
fn minimal_frame_owned_activity_leaves_focused_tool_in_transcript() {
    let stream = StreamState {
        active: true,
        last_activity_kind: Some(ToolActivityKind::Command),
        activity: activity_count(ToolActivityKind::Command),
        token_progress: TurnTokens {
            input: TokenCount::Estimated(50_000),
            output: TokenCount::Estimated(1_250),
        },
        ..StreamState::default()
    };
    let activity = ActivityProjection::ToolSlot {
        entry: trogonai_harness_output::EntryId::new(123),
        fallback_label: "● Running\x1b[0m \x1b[38;5;245mzig build test\x1b[0m\n".to_owned(),
        active: true,
        kind: ToolActivityKind::Command,
        thinking_label: None,
    };
    let ctx = RenderContext {
        stream: stream.clone(),
        model: "rust-model",
        activity,
        ..test_context(stream)
    };
    let mut buf = [0_u8; 256];
    let (label, _) = thinking_label_and_tone(&frame_owned_activity_projection(
        &mut buf,
        &TranscriptRuntime::default(),
        &ctx,
        false,
    ));
    assert_eq!(label, "• Thinking (↑50k ↓1.2k)");

    let streaming_ctx = RenderContext {
        writing_response: true,
        ..RenderContext {
            stream: StreamState {
                active: true,
                last_activity_kind: Some(ToolActivityKind::Command),
                activity: activity_count(ToolActivityKind::Command),
                token_progress: TurnTokens {
                    input: TokenCount::Estimated(50_000),
                    output: TokenCount::Estimated(1_250),
                },
                ..StreamState::default()
            },
            model: "rust-model",
            activity: ActivityProjection::ToolSlot {
                entry: trogonai_harness_output::EntryId::new(123),
                fallback_label: "● Running\x1b[0m \x1b[38;5;245mzig build test\x1b[0m\n".to_owned(),
                active: true,
                kind: ToolActivityKind::Command,
                thinking_label: None,
            },
            ..test_context(StreamState::default())
        }
    };
    let mut streaming_buf = [0_u8; 256];
    let (label, _) = thinking_label_and_tone(&frame_owned_activity_projection(
        &mut streaming_buf,
        &TranscriptRuntime::default(),
        &streaming_ctx,
        false,
    ));
    assert_eq!(
        label, "• Thinking (↑50k ↓1.2k)",
        "a running turn always names the phase it is in, whether or not it is printing"
    );
}

#[test]
fn minimal_connected_tool_label_clips_with_an_ellipsis() {
    let projection = ActivityProjection::ToolSlot {
        entry: trogonai_harness_output::EntryId::new(123),
        fallback_label: "● Running\x1b[0m \x1b[38;5;245mzig build test with a deliberately long target\x1b[0m\n"
            .to_owned(),
        active: true,
        kind: ToolActivityKind::Command,
        thinking_label: Some("• Thinking".to_owned()),
    };

    let mut label = Vec::new();
    append_activity_tool_label(&mut label, &projection, 24);

    let rendered = String::from_utf8(label).expect("utf8 label");
    assert!(rendered.starts_with("\x1b[38;5;245m└ Running"));
    assert!(!rendered.contains("\x1b[1m"));
    assert!(rendered.contains('…'));
    assert!(!rendered.contains('\n'));
    assert!(visible_width_ignoring_ansi(&rendered) <= 24);
}

#[test]
fn frame_owned_activity_preserves_route_recovery_status_tone() {
    let ctx = RenderContext {
        activity: ActivityProjection::TurnThinking {
            label: "⚠ API error · attempt 1/3 failed · retrying".to_owned(),
            tone: Tone::Warning,
        },
        ..test_context(StreamState::default())
    };
    let mut buf = [0_u8; 256];
    let (label, tone) = thinking_label_and_tone(&frame_owned_activity_projection(
        &mut buf,
        &TranscriptRuntime::default(),
        &ctx,
        false,
    ));
    assert_eq!(tone, Tone::Warning);
    assert_eq!(label, "⚠ API error · attempt 1/3 failed · retrying");

    let question_ctx = RenderContext {
        question: Some(QuestionProjection {
            current_entry: None,
            current_index: 0,
            entry_count: 0,
        }),
        ..RenderContext {
            activity: ActivityProjection::TurnThinking {
                label: "⚠ API error · attempt 1/3 failed · retrying".to_owned(),
                tone: Tone::Warning,
            },
            ..test_context(StreamState::default())
        }
    };
    assert_eq!(
        frame_owned_activity_projection(&mut buf, &TranscriptRuntime::default(), &question_ctx, false),
        ActivityProjection::None
    );
}

#[test]
fn frame_owned_activity_shows_live_streaming_token_progress() {
    let stream = StreamState {
        active: true,
        token_progress: TurnTokens {
            input: TokenCount::Estimated(50_000),
            output: TokenCount::Estimated(1_250),
        },
        ..StreamState::default()
    };
    let ctx = RenderContext {
        stream: stream.clone(),
        writing_response: true,
        model: "rust-model",
        activity: ActivityProjection::None,
        ..test_context(stream)
    };
    let mut buf = [0_u8; 256];
    let (label, tone) = thinking_label_and_tone(&frame_owned_activity_projection(
        &mut buf,
        &TranscriptRuntime::default(),
        &ctx,
        false,
    ));
    assert_eq!(label, "• Thinking (↑50k ↓1.2k)");
    assert_eq!(tone, Tone::Thinking);

    let drained_ctx = RenderContext {
        writing_response: false,
        stream: StreamState {
            active: true,
            token_progress: TurnTokens {
                input: TokenCount::Estimated(50_000),
                output: TokenCount::Estimated(1_250),
            },
            ..StreamState::default()
        },
        model: "rust-model",
        activity: ActivityProjection::None,
        ..test_context(StreamState::default())
    };
    let mut drained_buf = [0_u8; 256];
    let (label, tone) = thinking_label_and_tone(&frame_owned_activity_projection(
        &mut drained_buf,
        &TranscriptRuntime::default(),
        &drained_ctx,
        false,
    ));
    assert_eq!(label, "• Thinking (↑50k ↓1.2k)");
    assert_eq!(tone, Tone::Thinking);

    let composing_ctx = RenderContext {
        writing_response: false,
        now_ms: 13_000,
        stream: StreamState {
            active: true,
            phase: TurnPhase::Running,
            timing: TurnTiming {
                started: Some(UnixMillis::new(1_000)),
                waiting_since: None,
            },
            token_progress: TurnTokens {
                input: TokenCount::Estimated(50_000),
                output: TokenCount::Estimated(1_250),
            },
            ..StreamState::default()
        },
        model: "rust-model",
        activity: ActivityProjection::None,
        ..test_context(StreamState::default())
    };
    let mut stalled_buf = [0_u8; 256];
    let (label, tone) = thinking_label_and_tone(&frame_owned_activity_projection(
        &mut stalled_buf,
        &TranscriptRuntime::default(),
        &composing_ctx,
        false,
    ));
    assert_eq!(label, "• Running (12s) (↑50k ↓1.2k)");
    assert_eq!(tone, Tone::Thinking);

    let tail_ctx = RenderContext {
        stream: StreamState {
            token_progress: TurnTokens {
                input: TokenCount::Estimated(50_000),
                output: TokenCount::Estimated(1_250),
            },
            ..StreamState::default()
        },
        completed_assistant_presentation_tail: true,
        model: "rust-model",
        activity: ActivityProjection::None,
        ..test_context(StreamState::default())
    };
    let mut tail_buf = [0_u8; 256];
    let (label, tone) = thinking_label_and_tone(&frame_owned_activity_projection(
        &mut tail_buf,
        &TranscriptRuntime::default(),
        &tail_ctx,
        false,
    ));
    assert_eq!(
        label, "  (↑50k ↓1.2k)",
        "the tail of a finished turn holds the marker column without naming a phase"
    );
    assert_eq!(tone, Tone::Neutral);
}

#[test]
fn static_turn_status_reserves_wrapped_activity_rows() {
    let label = "⚠ API access denied · HTTP 403 · Provider: wafer · Your team has restricted access to this provider. Contact the owner of the account.";
    let danger = ActivityProjection::TurnThinking {
        label: label.to_owned(),
        tone: Tone::Danger,
    };
    let thinking = ActivityProjection::TurnThinking {
        label: label.to_owned(),
        tone: Tone::Thinking,
    };

    assert_eq!(activity_projection_rows(&thinking, 42), 1);
    assert!(activity_projection_rows(&danger, 42) > 1);
    assert_eq!(activity_projection_rows(&danger, 160), 1);
}

#[test]
fn static_turn_status_wraps_at_word_boundaries() {
    let label = "⚠ aaaaaaaa bbbbbbbbbbb";
    let projection = ActivityProjection::TurnThinking {
        label: label.to_owned(),
        tone: Tone::Danger,
    };

    assert_eq!(activity_projection_rows(&projection, 12), 3);
    assert_eq!(activity_projection_rows(&projection, 30), 1);
}

#[test]
fn frame_owned_activity_uses_clipped_command_activity_label() {
    let ctx = RenderContext {
        stream: StreamState {
            active: true,
            last_activity_kind: Some(ToolActivityKind::Command),
            activity: activity_count(ToolActivityKind::Command),
            token_progress: TurnTokens {
                input: TokenCount::Estimated(10),
                output: TokenCount::Estimated(20),
            },
            ..StreamState::default()
        },
        activity: ActivityProjection::ToolSlot {
            entry: trogonai_harness_output::EntryId::new(123),
            fallback_label: "running read-only tools".to_owned(),
            active: true,
            kind: ToolActivityKind::Command,
            thinking_label: None,
        },
        ..test_context(StreamState::default())
    };
    let mut buf = [0_u8; 256];
    let (label, tone) = thinking_label_and_tone(&frame_owned_activity_projection(
        &mut buf,
        &TranscriptRuntime::default(),
        &ctx,
        false,
    ));
    assert_eq!(tone, Tone::Thinking);
    assert_eq!(label, "• Thinking (↑10 ↓20)");
}

fn question_options() -> [crate::question_ui::QuestionPanelOption<'static>; 2] {
    [
        crate::question_ui::QuestionPanelOption {
            label: "vercel",
            description: None,
            is_freeform: false,
        },
        crate::question_ui::QuestionPanelOption {
            label: "other",
            description: None,
            is_freeform: true,
        },
    ]
}

fn question_projection<'a>(
    options: &'a [crate::question_ui::QuestionPanelOption<'a>],
    choice_index: usize,
) -> QuestionProjection<'a> {
    QuestionProjection {
        current_entry: Some(QuestionPanelEntry {
            question: "Which gateway?",
            options,
            choice_index,
            freeform_buffer: "",
            freeform_cursor: 0,
        }),
        current_index: 0,
        entry_count: 1,
    }
}

#[test]
fn a_resolved_question_batch_selects_no_freeform_option() {
    let projection = QuestionProjection {
        current_entry: None,
        current_index: 1,
        entry_count: 1,
    };
    assert!(!projection.is_freeform_selected());
}

#[test]
fn the_freeform_option_is_recognized_only_when_it_is_highlighted() {
    let options = question_options();
    assert!(!question_projection(&options, 0).is_freeform_selected());
    assert!(question_projection(&options, 1).is_freeform_selected());
}

#[test]
fn a_highlight_past_the_last_option_reads_as_the_last_one() {
    let options = question_options();
    assert!(question_projection(&options, 99).is_freeform_selected());
}

#[test]
fn a_question_offering_no_options_selects_nothing() {
    assert!(!question_projection(&[], 0).is_freeform_selected());
}

#[test]
fn steering_banner_reserves_message_rows_and_one_composer_gap() {
    for waiting in [false, true] {
        assert_eq!(
            steering_banner_rows_for_messages(&["first\nsecond\nthird"], waiting, 80),
            if waiting { 3 } else { 0 }
        );
    }
    assert_eq!(steering_banner_rows_for_messages(&[], true, 80), 0);
    assert_eq!(steering_banner_rows_for_messages(&["first", "second"], false, 80), 0);
    assert_eq!(
        steering_banner_rows_for_messages(&["first steering message", "second steering message"], true, 12),
        5
    );
}

#[test]
fn steering_preview_layout_retains_prefix_slices_at_row_boundaries() {
    let cases = [
        ("first\r\nsecond\nthird", 20_u16, "first", "second", true),
        ("abcdefghij", 4, "abcd", "efg", true),
        ("abcd\nefgh", 4, "abcd", "efgh", false),
        ("one two three", 7, "one two", "three", false),
        ("abc \ndef", 3, "abc", "def", false),
        ("界海語", 3, "界", "海", true),
        ("first\n\nthird", 20, "first", "", true),
    ];
    for (text, width, first, second, truncated) in cases {
        let layout = steering_message_layout(text, width, false, 2);
        assert_eq!(layout.row_count, 2);
        assert_eq!(layout.rows[0], first);
        assert_eq!(layout.rows[1], second);
        assert_eq!(layout.truncated, truncated);
    }
}

trait TestRenderContext {
    fn with_now_ms(self, now_ms: i64) -> RenderContext<'static>;
}

impl TestRenderContext for RenderContext<'static> {
    fn with_now_ms(mut self, now_ms: i64) -> RenderContext<'static> {
        self.now_ms = now_ms;
        self
    }
}
