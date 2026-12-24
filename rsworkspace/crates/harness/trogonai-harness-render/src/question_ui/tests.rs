use trogonai_harness_text::width::visible_width_ignoring_ansi;

use super::*;

mod constants;
use constants::{NO, OTHER, YES};

fn panel<'a>(
    question: &'a str,
    options: &'a [QuestionPanelOption<'a>],
    choice_index: usize,
    freeform_buffer: &'a str,
    freeform_cursor: usize,
) -> QuestionPanel<'a> {
    QuestionPanel {
        current: Some(QuestionPanelEntry {
            question,
            options,
            choice_index,
            freeform_buffer,
            freeform_cursor,
        }),
    }
}

fn assert_rows_match(projection: QuestionPanel<'_>, width: u16) {
    let text = compose_question_panel_text(projection, width, &RenderTheme::default());
    let mut start = 0;
    let mut rows = 0;
    while start < text.len() {
        let _ = next_panel_line(&text, &mut start);
        rows += 1;
    }
    assert_eq!(question_panel_rows_for_layout(projection, width), rows);
}

fn visible_indent_before(text: &str, needle: &str) -> usize {
    let needle_start = text.find(needle).expect("needle");
    let line_start = text[..needle_start].rfind('\n').map_or(0, |index| index + 1);
    visible_width_ignoring_ansi(&text[line_start..needle_start])
}

#[test]
fn an_empty_projection_is_one_blank_row() {
    let projection = QuestionPanel::default();
    assert_eq!(
        compose_question_panel_text(projection, 80, &RenderTheme::default()),
        "\n"
    );
    assert_eq!(question_panel_rows_for_layout(projection, 80), 1);
}

#[test]
fn the_panel_renders_question_options_descriptions_and_no_hint() {
    let options = [
        YES,
        NO,
        QuestionPanelOption {
            label: "Maybe",
            description: Some("decide later"),
            is_freeform: false,
        },
        OTHER,
    ];
    let projection = panel("Should we proceed?", &options, 0, "", 0);
    let text = compose_question_panel_text(projection, 80, &RenderTheme::default());
    assert!(text.contains("Should we proceed?"));
    assert!(text.contains("Yes"));
    assert!(text.contains("go ahead"));
    assert!(!text.contains("Use numbers"));
    assert!(!text.contains('❯'));
    assert_rows_match(projection, 80);
}

#[test]
fn long_question_and_option_text_wrap_without_ellipsis() {
    let options = [QuestionPanelOption {
        label: "Run the complete verification suite before pushing",
        description: None,
        is_freeform: false,
    }];
    let projection = panel(
        "Which verification steps should run before this branch is pushed?",
        &options,
        0,
        "",
        0,
    );
    let text = compose_question_panel_text(projection, 32, &RenderTheme::default());
    assert!(text.contains("Which verification steps"));
    assert!(text.contains("verification suite"));
    assert_eq!(visible_indent_before(&text, "verification suite"), 7);
    assert!(!text.contains('…'));
    assert_rows_match(projection, 32);
}

#[test]
fn only_the_projected_entry_is_rendered_and_selection_is_style_only() {
    let options = [
        QuestionPanelOption {
            label: "One",
            description: None,
            is_freeform: false,
        },
        QuestionPanelOption {
            label: "Two",
            description: None,
            is_freeform: false,
        },
    ];
    let theme = RenderTheme::default();
    let text = compose_question_panel_text(panel("Q1?", &options, 0, "", 0), 60, &theme);
    assert!(text.contains("Q1?"));
    assert!(!text.contains("Question 2 of 3"));
    assert!(!text.contains('❯'));
    assert!(text.contains(&format!("{}    1) One", theme.selected_completion_style)));
    assert!(text.contains(&format!("{}    2) Two", theme.dim_style)));
}

#[test]
fn descriptions_wrap_in_their_measured_column() {
    let options = [
        QuestionPanelOption {
            label: "Thorough",
            description: Some("Run the complete verification suite before pushing this branch"),
            is_freeform: false,
        },
        NO,
    ];
    let projection = panel("Which action should I take?", &options, 0, "", 0);
    let text = compose_question_panel_text(projection, 60, &RenderTheme::default());
    assert_eq!(
        visible_indent_before(&text, "Run the complete verification"),
        question_description_column(60) - 1
    );
    assert_eq!(
        visible_indent_before(&text, "suite before pushing this"),
        question_description_column(60) - 1
    );
    assert_rows_match(projection, 60);
}

#[test]
fn an_unselected_freeform_slot_shows_its_dim_placeholder() {
    let options = [YES, NO, OTHER];
    let theme = RenderTheme::default();
    let text = compose_question_panel_text(panel("Proceed?", &options, 0, "", 0), 60, &theme);
    assert!(text.contains(FREEFORM_OPTION_LABEL));
    assert!(text.contains(theme.dim_style.as_ref()));
}

#[test]
fn a_selected_empty_freeform_slot_shows_only_the_reverse_cursor() {
    let options = [YES, NO, OTHER];
    let text = compose_question_panel_text(panel("Proceed?", &options, 2, "", 0), 60, &RenderTheme::default());
    assert!(!text.contains(FREEFORM_OPTION_LABEL));
    assert!(text.contains(REVERSE_STYLE));
}

#[test]
fn selected_freeform_text_wraps_with_a_measured_cursor_row() {
    let options = [YES, NO, OTHER];
    let answer = "abcdefghijklmnopqrstuvwxyz0123456789";
    let projection = panel("Should we proceed?", &options, 2, answer, answer.len());
    let text = compose_question_panel_text(projection, 24, &RenderTheme::default());
    assert!(text.contains("abcdefghijklmnopq"));
    assert!(text.contains("rstuvwxyz01234567"));
    assert!(text.contains("89"));
    assert!(!text.contains('…'));
    assert!(text.lines().all(|line| visible_width_ignoring_ansi(line) <= 24));
    assert_eq!(question_panel_rows_for_layout(projection, 24), 9);
    assert_rows_match(projection, 24);
}

#[test]
fn exact_width_and_hard_break_freeform_cursors_get_continuation_rows() {
    let options = [YES, NO, OTHER];
    let exact = "abcdefghijklmnopq";
    let exact_projection = panel("Should we proceed?", &options, 2, exact, exact.len());
    let exact_text = compose_question_panel_text(exact_projection, 24, &RenderTheme::default());
    assert!(exact_text.contains("\n       \x1b[7m "));
    assert_rows_match(exact_projection, 24);

    let hard = "first line\nsecond line";
    let hard_projection = panel("Should we proceed?", &options, 2, hard, hard.len());
    let hard_text = compose_question_panel_text(hard_projection, 24, &RenderTheme::default());
    assert!(hard_text.contains("first line"));
    assert!(hard_text.contains("second line"));
    assert_rows_match(hard_projection, 24);
}

#[test]
fn resolved_answers_and_cancellation_match_terminal_layout() {
    let answers = [QuestionAnswer::new("Q0?", "Alpha"), QuestionAnswer::new("Q1?", "Beta")];
    let theme = RenderTheme::default();
    let text = compose_question_resolutions(&answers, false, 60, &theme);
    assert!(text.starts_with("  1) Q0?\n"));
    assert!(text.contains("     Alpha"));
    assert!(text.contains("\n  2) Q1?\n"));
    assert!(text.contains("     Beta"));
    assert!(!text.contains("User answered"));
    assert_eq!(
        compose_question_resolutions(&answers, true, 60, &theme),
        format!("{}▪{RESET_STYLE} Cancelled\n", theme.red_style)
    );
}

#[test]
fn live_and_replayed_multiline_answers_share_layout_at_every_width() {
    let answers = [
        QuestionAnswer::new("Choose one\ncarefully", "line-one\nline-two\nline-three"),
        QuestionAnswer::new("Should I ship it?", "Thorough"),
    ];
    let theme = RenderTheme::default();
    for cols in [60, 12] {
        assert_eq!(
            compose_question_resolutions(&answers, false, cols, &theme),
            compose_resolved_question_answers(&answers, cols, &theme)
        );
    }
    let text = compose_resolved_question_answers(&answers[..1], 60, &theme);
    assert_eq!(
        text,
        format!(
            "  1) Choose one\n     carefully\n{}     line-one{RESET_STYLE}\n{}     line-two{RESET_STYLE}\n{}     line-three{RESET_STYLE}\n",
            theme.statusline_style, theme.statusline_style, theme.statusline_style
        )
    );
}

#[test]
fn resolved_fields_truncate_by_display_width() {
    let answers = [QuestionAnswer::new("🙂🙂🙂", "abcdef")];
    let theme = RenderTheme::default();
    let text = compose_resolved_question_answers(&answers, 8, &theme);
    assert!(text.starts_with("  1) 🙂…\n"));
    assert!(text.contains("     ab…"));
}

#[test]
fn next_panel_line_preserves_empty_rows_and_advances_to_the_end() {
    let mut start = 0;
    let text = "one\n\ntwo";
    assert_eq!(next_panel_line(text, &mut start), "one");
    assert_eq!(next_panel_line(text, &mut start), "");
    assert_eq!(next_panel_line(text, &mut start), "two");
    assert_eq!(next_panel_line(text, &mut start), "");
}

#[test]
fn content_width_is_always_positive() {
    assert_eq!(content_width(0, 0).get(), 1);
}
