use trogonai_harness_commands::SLASH_REGISTRY;
use trogonai_harness_text::width::visible_width_ignoring_ansi;
use trogonai_harness_types::UnixMillis;
use trogonai_harness_usage::cache::Stamped;
use trogonai_harness_usage::codex::{self, Breakdown};
use trogonai_harness_usage::dashboard::{Snapshot, Status};
use trogonai_harness_usage::grok;
use trogonai_harness_usage::report::Scope;
use trogonai_harness_usage::view::Views;

use super::*;

#[test]
fn input_rows_are_capped_at_the_configured_boundary() {
    assert_eq!(input_row_limit(4), 1);
    assert_eq!(input_row_limit(8), 5);
    assert_eq!(
        capped_input_rows(3, 4, true),
        CappedInputRows {
            row_limit: 1,
            total_lines: 1,
            input_extra: 0,
        }
    );
    assert_eq!(capped_input_rows(3, 8, false).input_extra, 0);
}

#[test]
fn queued_summary_counts_messages_and_paused_state_drops_the_affordance() {
    let theme = RenderTheme::default();
    assert!(compose_queued_summary_row(&theme, 1, false, 80).contains("1 queued message · ↑ to edit"));
    let paused = compose_queued_summary_row(&theme, 2, true, 80);
    assert!(paused.contains("2 queued messages"));
    assert!(!paused.contains("↑ to edit"));
}

/// Width 50 is chosen to land on the row's second variant, which has no counterpart in the
/// old three-variant palette (that palette's next narrower option after the widest was the
/// third variant here) -- so seeing it at all is evidence of the five-variant palette, not
/// just evidence of *a* fallback.
#[test]
fn models_menu_hint_row_distinguishes_five_variants_from_the_old_three() {
    let theme = RenderTheme::default();

    let widest = compose_models_menu_hint_row(&theme, 80, false);
    assert!(widest.contains("↑↓ navigate     tab provider     enter use     esc close"));

    let second = compose_models_menu_hint_row(&theme, 50, false);
    assert!(
        second.contains("↑↓ navigate  tab provider  enter use  esc close"),
        "a width that fits the second variant but not the widest one should show it, \
             not skip straight to a narrower variant the way the deleted three-variant \
             palette would have -- got {second:?}"
    );
    assert!(visible_width_ignoring_ansi(&second) <= 50);

    let fourth = compose_models_menu_hint_row(&theme, 25, false);
    assert!(
        fourth.contains("enter use  esc close"),
        "a width that fits the fourth variant but not the third should show it, not the \
             deleted three-variant palette's \"enter esc\" fallback -- got {fourth:?}"
    );
    assert!(visible_width_ignoring_ansi(&fourth) <= 25);

    let narrowest = compose_models_menu_hint_row(&theme, 9, false);
    assert!(narrowest.contains("enter esc"));

    let ctrl_c = compose_models_menu_hint_row(&theme, 80, true);
    assert!(ctrl_c.contains("press ctrl+c again to exit"));
}

#[test]
fn slash_menu_hint_keeps_controls_width_safe() {
    let theme = RenderTheme::default();
    let wide = compose_slash_menu_hint_row(&theme, 80);
    assert!(wide.contains("↑↓ navigate     enter use     esc close"));
    assert!(visible_width_ignoring_ansi(&wide) <= 80);

    let narrow = compose_slash_menu_hint_row(&theme, 12);
    assert!(narrow.contains("enter esc"));
    assert!(visible_width_ignoring_ansi(&narrow) <= 12);
}

#[test]
fn visible_rows_distinguish_hard_newlines_and_soft_wraps() {
    let theme = RenderTheme::default();
    let hard = Source::new(b"abcd\nefgh", 9, 6);
    let soft = Source::new(b"abcdefgh", 8, 6);
    let hard_summary = visual_layout::summarize(hard, None);
    let soft_summary = visual_layout::summarize(soft, None);

    assert_eq!(hard_summary.total_rows, 2);
    assert_eq!(hard_summary.total_rows, soft_summary.total_rows);
    let rows = compose_visible_input_rows(
        &theme,
        hard,
        visual_layout::visible_window(hard_summary.cursor.row_index, hard_summary.total_rows, 2),
        InputAppearance::Lines,
        ComposerPrefixStyle::Arrow,
    );
    assert_eq!(rows.rows.len(), 2);
    assert!(rows.rows[0].contains("❯ abcd"));
    assert!(rows.rows[1].contains("  efgh"));
}

#[test]
fn full_width_rows_avoid_clear_to_end_of_line() {
    let theme = RenderTheme::default();
    let full_source = Source::new(b"12345", 5, 7);
    let short_source = Source::new(b"1234", 4, 7);
    let window = VisibleWindow {
        first_row: 0,
        row_count: 1,
    };

    let full = compose_visible_input_rows(
        &theme,
        full_source,
        window,
        InputAppearance::Lines,
        ComposerPrefixStyle::Arrow,
    );
    let short = compose_visible_input_rows(
        &theme,
        short_source,
        window,
        InputAppearance::Lines,
        ComposerPrefixStyle::Arrow,
    );
    assert!(!full.rows[0].contains("\x1b[K"));
    assert!(short.rows[0].contains("\x1b[K"));
}

#[test]
fn clipped_input_marks_hidden_rows_for_arrow_and_rail_chrome() {
    let theme = RenderTheme::default();
    let input = b"first line\nsecond line\n";
    let source = Source::new(input, input.len(), 40);
    let summary = visual_layout::summarize(source, None);
    let window = visual_layout::visible_window(summary.cursor.row_index, summary.total_rows, 1);

    let arrow = compose_visible_input_rows(
        &theme,
        source,
        window,
        InputAppearance::Lines,
        ComposerPrefixStyle::Arrow,
    );
    let rail = compose_visible_input_rows(
        &theme,
        source,
        window,
        InputAppearance::Lines,
        ComposerPrefixStyle::Rail,
    );
    assert_eq!(window.first_row, 2);
    assert!(arrow.rows[0].contains("↑ "));
    assert!(rail.rows[0].contains("┃↑"));
    assert!(visible_width_ignoring_ansi(&arrow.rows[0]) <= 40);
    assert!(visible_width_ignoring_ansi(&rail.rows[0]) <= 40);
}

#[test]
fn selected_input_changes_style_without_changing_width() {
    let theme = RenderTheme::default();
    let plain = Source::new(b"alpha beta", 5, 20);
    let mut selected = plain;
    selected.selection = trogonai_harness_types::Span::new(0, 5);
    let window = VisibleWindow {
        first_row: 0,
        row_count: 1,
    };
    let plain_rows = compose_visible_input_rows(
        &theme,
        plain,
        window,
        InputAppearance::Lines,
        ComposerPrefixStyle::Arrow,
    );
    let selected_rows = compose_visible_input_rows(
        &theme,
        selected,
        window,
        InputAppearance::Lines,
        ComposerPrefixStyle::Arrow,
    );

    assert!(selected_rows.rows[0].contains("\x1b[7ma"));
    assert_eq!(
        visible_width_ignoring_ansi(&plain_rows.rows[0]),
        visible_width_ignoring_ansi(&selected_rows.rows[0])
    );
}

#[test]
fn inline_completion_suffix_is_dim_and_clipped_to_row_width() {
    let theme = RenderTheme::default();
    let mut row = String::from("❯ explain $man\x1b[K");
    let used = visible_width_ignoring_ansi(&row);
    append_inline_completion_suffix(
        &mut row,
        u16::try_from(used + 4).expect("small test width"),
        "aged-menu",
        InputAppearance::Lines,
        &theme,
    );

    assert!(row.contains(theme.dim_style.as_ref()));
    assert!(row.contains("aged"));
    assert!(!row.contains("aged-"));
    assert_eq!(visible_width_ignoring_ansi(&row), used + 4);
}

#[test]
fn queued_prompt_card_uses_composer_chrome_and_newline_terminated_rows() {
    let theme = RenderTheme::default();
    let source = Source::new(b"queued one\nqueued two", 0, 40);
    let rail = compose_queued_prompt_card(&theme, source, InputAppearance::Lines, ComposerPrefixStyle::Rail);
    let arrow = compose_queued_prompt_card(&theme, source, InputAppearance::Lines, ComposerPrefixStyle::Arrow);

    assert_eq!(rail.matches('┃').count(), 2);
    assert_eq!(rail.matches('\n').count(), 2);
    assert!(arrow.contains("❯ queued one"));
    assert!(arrow.contains("  queued two"));
}

#[test]
fn raw_geometry_hides_slash_picker_when_no_candidates_match() {
    let ctx = RenderContext::default();
    let source = Source::new(b"/hezzzzz", 8, 80);
    let geometry = measure_raw_input_geometry(
        &ctx,
        source,
        SLASH_REGISTRY,
        &[],
        20,
        true,
        InlinePickerState::default(),
    );

    assert!(!geometry.show_slash_query);
    assert_eq!(geometry.slash_completion_count, 0);
    assert_eq!(geometry.picker_start_col, 1);
}

#[test]
fn prepared_geometry_reuses_a_precomputed_slash_completion_count() {
    let ctx = RenderContext::default();
    let source = Source::new(b"/mo", 3, 80);
    let geometry = measure_raw_input_geometry_prepared(
        &ctx,
        source,
        SLASH_REGISTRY,
        &[],
        20,
        true,
        InlinePickerState::default(),
        Some(4),
    );

    assert!(geometry.show_slash_query);
    assert_eq!(geometry.slash_completion_count, 4);
}

#[test]
fn auth_picker_hint_replaces_the_status_line_on_root_stage() {
    let theme = RenderTheme::default();
    let ctx = RenderContext {
        auth_picker: PickerView {
            active: true,
            stage: PickerStage::Root,
            ..PickerView::default()
        },
        ..RenderContext::default()
    };
    let row = compose_hint_row(&theme, false, None, &ctx, None, 80);
    assert!(row.contains("enter open"));
    assert!(!row.contains("rust-model-x"));
}

#[test]
fn mcp_menu_hint_row_shows_catalog_controls_on_tool_section() {
    let theme = RenderTheme::default();
    let row = compose_mcp_menu_hint_row(
        &theme,
        80,
        false,
        McpMenuHintProjection {
            screen: McpMenuHintScreen::Browse,
            section: McpMenuHintSection::Tools,
            ..McpMenuHintProjection::default()
        },
    );
    assert!(row.contains("/ filter"));
}

#[test]
fn raw_geometry_projects_argument_completion_anchor_after_leading_space() {
    let ctx = RenderContext::default();
    let input = "  /sandbox ";
    let geometry = measure_raw_input_geometry(
        &ctx,
        Source::new(input.as_bytes(), input.len(), 80),
        SLASH_REGISTRY,
        &[],
        20,
        true,
        InlinePickerState::default(),
    );

    assert_eq!(
        geometry.summary.anchor.map(|anchor| anchor.raw_offset),
        Some(input.len())
    );
    assert!(geometry.picker_start_col > 1);
}

#[test]
fn queued_editor_geometry_hides_the_standalone_composer() {
    let ctx = RenderContext {
        queued_editor: Some(crate::footer_render_input::QueuedEditor {
            bytes: "first queued line\nsecond queued line",
            cursor: 0,
            entities: crate::footer_render_input::ComposerEntities::default(),
        }),
        ..RenderContext::default()
    };
    let input = b"first queued line\nsecond queued line";
    let geometry = measure_raw_input_geometry(
        &ctx,
        Source::new(input, input.len(), 12),
        SLASH_REGISTRY,
        &[],
        20,
        true,
        InlinePickerState::default(),
    );

    assert_eq!(geometry.summary.total_rows, 1);
    assert_eq!(geometry.total_lines, 1);
    assert_eq!(geometry.input_extra, 0);
    assert_eq!(geometry.summary.cursor.raw_offset, 0);
}

#[test]
fn question_hint_owns_status_row_and_right_aligns_batch_progress() {
    let theme = RenderTheme::default();
    let ctx = RenderContext {
        model: "rust-model-x",
        upgrade_status: "Update installed",
        question: Some(crate::footer_render_input::QuestionProjection {
            current_entry: Some(crate::question_ui::QuestionPanelEntry {
                question: "Which gateway?",
                options: &[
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
                ],
                choice_index: 0,
                freeform_buffer: "",
                freeform_cursor: 0,
            }),
            current_index: 0,
            entry_count: 3,
        }),
        ..RenderContext::default()
    };
    let row = compose_hint_row(
        &theme,
        false,
        None,
        &ctx,
        Some(QuestionInteraction {
            option_count: 4,
            freeform_selected: false,
            current_index: 0,
            entry_count: 3,
        }),
        120,
    );

    assert!(row.contains("1–4 choose now"));
    assert!(row.contains("Question 1 of 3"));
    assert!(!row.contains("rust-model-x"));
    assert!(!row.contains("Update installed"));
    assert!(visible_width_ignoring_ansi(&row) <= 120);
}

#[test]
fn danger_status_uses_compact_fallback_and_yields_to_quit_hint() {
    let theme = RenderTheme::default();
    let mut ctx = RenderContext {
        danger_status: "YOLO enabled: permissions and sandboxing disabled",
        danger_status_compact: "YOLO: unrestricted",
        ..RenderContext::default()
    };
    assert_eq!(danger_status_text(false, &ctx, 24), "YOLO: unrestricted");
    let compact = compose_hint_row(&theme, false, None, &ctx, None, 24);
    assert!(compact.contains("YOLO: unrestricted"));

    ctx.ctrl_c_pending = true;
    assert_eq!(danger_status_text(false, &ctx, 60), "");
    let pending = compose_hint_row(&theme, false, None, &ctx, None, 60);
    assert!(pending.contains("press ctrl+c again to exit"));
    assert!(!pending.contains("YOLO"));
}

#[test]
fn armed_interrupt_hint_outranks_clear_and_danger_and_shrinks() {
    let theme = RenderTheme::default();
    let mut ctx = RenderContext {
        model: "rust-model-x",
        esc_interrupt_armed: true,
        esc_clear_armed: true,
        danger_status: "danger",
        danger_status_compact: "danger",
        ..RenderContext::default()
    };

    let wide = compose_hint_row(&theme, false, None, &ctx, None, 96);
    assert!(wide.contains("esc again to interrupt"));
    assert!(!wide.contains("esc again to clear"));
    assert!(!wide.contains("danger"));

    assert!(
        (1..96).any(|width| { compose_hint_row(&theme, false, None, &ctx, None, width).contains("esc esc interrupt") })
    );

    let narrow = compose_hint_row(&theme, false, None, &ctx, None, 18);
    assert!(narrow.contains("esc esc to"));

    ctx.esc_interrupt_armed = false;
    let clear = compose_hint_row(&theme, false, None, &ctx, None, 96);
    assert!(clear.contains("esc again to clear"));
}

#[test]
fn steering_rows_use_the_dotted_rail_without_an_escape_hint() {
    let theme = RenderTheme::default();
    let first = compose_steering_message_rows(&theme, "First steer", 80, 2, true);
    let second = compose_steering_message_rows(&theme, "Second steer", 80, 2, true);

    assert_eq!(first.rows.len(), 1);
    assert_eq!(second.rows.len(), 1);
    assert!(first.rows[0].contains("┋ First steer"));
    assert!(second.rows[0].contains("┋ Second steer"));
    assert!(!first.rows[0].contains("Esc to steer now"));
    assert!(!second.rows[0].contains("Esc to steer now"));
}

#[test]
fn steering_preview_preserves_the_first_two_lines_and_hides_the_rest() {
    let theme = RenderTheme::default();
    let rows = compose_steering_message_rows(&theme, "what is this\r\nLockfile\tfailed\nHIDDEN_TAIL", 40, 2, true);

    assert_eq!(rows.rows.len(), 2);
    let first = strip_style(&rows.rows[0], &theme.dim_style);
    let second = strip_style(&rows.rows[1], &theme.dim_style);
    assert_eq!(first, "┋ what is this");
    assert_eq!(second, "┋ Lockfile failed…");
}

#[test]
fn steering_preview_keeps_the_beginning_of_long_paragraphs() {
    let theme = RenderTheme::default();
    let message = "one two three four five six seven eight nine ten HIDDEN_END";
    let rows = compose_steering_message_rows(&theme, message, 18, 2, true);

    assert_eq!(rows.rows.len(), 2);
    assert!(rows.rows[0].contains("┋ one two three"));
    assert!(rows.rows[1].contains("┋ "));
    assert!(rows.rows[1].contains("┋ four five six…"));
    for row in &rows.rows {
        assert!(!row.contains("HIDDEN_END"));
        assert!(!row.contains("Esc to steer now"));
        assert!(visible_width_ignoring_ansi(row) <= 18);
    }
}

#[test]
fn usage_hints_offer_only_the_keys_each_usage_state_handles() {
    let now = UnixMillis::new(1_000_000);
    let gateway = Snapshot {
        views: Views::build(None, now),
        status: Status::Ready,
        label: "team".to_owned(),
        now,
        scope: Some(Scope::Member),
        codex: None,
        grok: None,
        local_since: None,
        plan_limits: None,
        plan_failure: None,
    };
    let codex_with = |breakdown: Option<Breakdown>| Snapshot {
        scope: Some(Scope::Codex),
        codex: Some(Stamped {
            at_ms: now,
            value: codex::Usage {
                plan: "plus".to_owned(),
                limits: Vec::new(),
                credits: None,
                spend_limit_reached: false,
                profile: None,
                breakdown,
            },
        }),
        ..gateway.clone()
    };
    let codex_periods = codex_with(Some(Breakdown { days: Vec::new() }));
    let codex_plan = codex_with(None);
    let grok_plan = Snapshot {
        scope: Some(Scope::Grok),
        grok: Some(Stamped {
            at_ms: now,
            value: grok::Usage {
                used_percent: None,
                period: None,
                resets_at_ms: None,
                products: Vec::new(),
                prepaid_cents: None,
                on_demand_used_cents: None,
                on_demand_cap_cents: None,
                settings: None,
            },
        }),
        ..gateway.clone()
    };

    let theme = RenderTheme::default();
    let open = |snapshot: Option<&Snapshot>, detail: bool| {
        let usage = UsageMenuProjection {
            active: true,
            detail,
            snapshot,
            ..UsageMenuProjection::default()
        };
        let row = compose_compact_command_menu_hint_row(&theme, 200, &CompactCommandMenuProjection::Usage(usage));
        assert!(visible_width_ignoring_ansi(&row) <= 200);
        strip_style(&row, &theme.dim_style)
    };

    let closed_only = open(None, false);
    assert!(closed_only.contains("esc close"));
    assert!(!closed_only.contains("r refresh") && !closed_only.contains("tab"));

    assert!(open(Some(&codex_periods), false).contains("tab period     r refresh     esc close"));

    for plan in [&codex_plan, &grok_plan] {
        let row = open(Some(plan), false);
        assert!(row.contains("r refresh     esc close"));
        assert!(!row.contains("tab") && !row.contains("↑↓"));
    }

    assert!(open(Some(&gateway), true).contains("↑↓ next model     esc back     r refresh"));
    assert!(
        open(Some(&gateway), false).contains("↑↓ model     enter detail     tab period     r refresh     esc close")
    );
}

fn strip_style(row: &str, style: impl AsRef<str>) -> String {
    row.strip_prefix(style.as_ref())
        .and_then(|rest| rest.strip_suffix(RESET_STYLE))
        .unwrap_or(row)
        .to_owned()
}
