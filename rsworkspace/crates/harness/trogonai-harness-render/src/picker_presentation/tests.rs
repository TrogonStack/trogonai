use std::path::PathBuf;

use trogonai_harness_auth::{AcquisitionAction, Choice, SourceSet};
use trogonai_harness_commands::SLASH_REGISTRY;
use trogonai_harness_skills::{SkillName, SkillSource};
use trogonai_harness_text::width::visible_width_ignoring_ansi;
use trogonai_harness_types::CredentialSource;
use trogonai_harness_workspace::MatchSpan;

use super::*;

#[test]
fn picker_counts_and_reserved_rows_match_footer_limits() {
    assert_eq!(picker_row_count(0), 1);
    assert_eq!(picker_row_count(2), 2);
    assert_eq!(picker_row_count(usize::MAX), MAX_MODEL_PICKER_ROWS);
    assert_eq!(active_list_picker_reserved_rows(5, 0, 0), 1);
    assert_eq!(active_list_picker_reserved_rows(u16::MAX, u16::MAX, u16::MAX), 1);
    assert_eq!(active_list_picker_reserved_rows(24, 0, 0), 6);
}

#[test]
fn file_picker_grows_taller_only_when_the_transcript_keeps_five_rows() {
    assert_eq!(file_picker_reserved_rows(40, 0, 0), 10);
    assert_eq!(file_picker_reserved_rows(24, 0, 0), 10);
    assert_eq!(file_picker_reserved_rows(18, 0, 0), 8);
    assert_eq!(file_picker_reserved_rows(16, 0, 0), 6);
    assert_eq!(file_picker_reserved_rows(12, 0, 0), 6);
    assert_eq!(file_picker_reserved_rows(6, 0, 0), 1);
    assert_eq!(file_picker_reserved_rows(20, 2, 4), 6);
}

#[test]
fn edge_scroll_waits_until_selection_moves_below_the_window() {
    assert_eq!(edge_scroll_picker_window(20, 0, 6).rows(), 0..6);
    assert_eq!(edge_scroll_picker_window(20, 5, 6).rows(), 0..6);
    assert_eq!(edge_scroll_picker_window(20, 6, 6).rows(), 1..7);
    assert_eq!(update_edge_scroll_picker_window_start(1, 20, 5, 6), 1);
}

#[test]
fn model_picker_rows_align_bare_selected_values() {
    let theme = RenderTheme::default();
    let row = compose_picker_option_row(&theme, PickerKind::ModelStage, 23, "high", true, 48);

    assert!(row.contains("\x1b[23G"));
    assert!(row.contains("high"));
    assert!(!row.contains("[high]"));
    assert!(visible_width_ignoring_ansi(&row) <= 48);
}

#[test]
fn slash_menu_layout_reserves_a_header_until_the_terminal_is_too_short() {
    let full = slash_menu_layout(SLASH_REGISTRY, "/", &[], 0, 0, picker_space(24))
        .expect("the built-in registry has slash commands");
    assert!(full.show_header);
    assert_eq!(full.selectable_rows, 6);
    assert_eq!(full.row_count, 8);

    let short = slash_menu_layout(SLASH_REGISTRY, "/", &[], 4, 0, picker_space(6))
        .expect("the built-in registry has slash commands");
    assert!(!short.show_header);
    assert_eq!(short.selectable_rows, 1);
    assert_eq!(short.window.rows(), 4..5);
    assert!(slash_menu_layout(SLASH_REGISTRY, "/permissions ", &[], 0, 0, picker_space(24),).is_none());
}

#[test]
fn slash_menu_header_and_rows_prioritize_information_by_width() {
    let theme = RenderTheme::default();
    let layout = slash_menu_layout(SLASH_REGISTRY, "/mo", &[], 0, 0, picker_space(24)).expect("model commands match");
    let header = compose_slash_menu_header_row(&theme, "/mo", layout, 80);
    assert!(header.contains("Commands"));
    assert!(visible_width_ignoring_ansi(&header) <= 80);

    let columns = mixed_slash_menu_column_widths(SLASH_REGISTRY, "/mo", &[], layout.window, true);
    let wide = compose_slash_menu_option_row(
        &theme,
        SLASH_REGISTRY,
        "/mo",
        &[],
        0,
        SlashMenuRowLayout {
            selected: true,
            column_widths: columns,
            width: 100,
            include_metadata: true,
        },
    );
    assert!(wide.contains("/model"));
    assert!(wide.contains("choose what model"));
    assert!(wide.contains("Model"));
    assert!(!wide.contains('❯'));

    let narrow = compose_slash_menu_option_row(
        &theme,
        SLASH_REGISTRY,
        "/mo",
        &[],
        0,
        SlashMenuRowLayout {
            selected: true,
            column_widths: columns,
            width: 42,
            include_metadata: true,
        },
    );
    assert!(narrow.contains("/model"));
    assert!(!narrow.contains("Model"));
    assert!(narrow.contains('…'));
    assert!(!narrow.contains('\n'));
}

#[test]
fn mixed_slash_completion_keeps_skills_ordered_after_commands() {
    let skills = [
        skill("metadata-first", "zig workflow", SkillSource::GlobalTrogonai),
        skill("zig-best-practices", "Zig guidance", SkillSource::GlobalCodex),
    ];
    assert_eq!(mixed_slash_completion_count(SLASH_REGISTRY, "/zig", &skills), 2);
    assert_eq!(
        nth_mixed_slash_completion_skill(SLASH_REGISTRY, "/zig", &skills, 0)
            .expect("the first match is a skill")
            .name()
            .as_str(),
        "zig-best-practices"
    );
    assert_eq!(
        nth_mixed_slash_completion_skill(SLASH_REGISTRY, "/zig", &skills, 1)
            .expect("the second match is a skill")
            .name()
            .as_str(),
        "metadata-first"
    );
    assert_eq!(
        nth_mixed_slash_completion_text(SLASH_REGISTRY, "/bal", &[], 0),
        Some("/balance")
    );
}

#[test]
fn mixed_slash_completion_excludes_skills_from_argument_completions() {
    let skills = [skill("sandbox-helper", "sandbox help", SkillSource::GlobalCodex)];
    let count = slash_completion_count(SLASH_REGISTRY, "/sandbox ");
    assert!(count > 0);
    assert_eq!(
        mixed_slash_completion_count(SLASH_REGISTRY, "/sandbox ", &skills),
        count
    );
    assert!(!mixed_slash_completion_is_skill(
        SLASH_REGISTRY,
        "/sandbox ",
        &skills,
        count
    ));
    assert!(nth_mixed_slash_completion_skill(SLASH_REGISTRY, "/sandbox ", &skills, count).is_none());
}

#[test]
fn legacy_completion_rows_align_commands_and_show_skill_sources() {
    let theme = RenderTheme::default();
    let window = edge_scroll_picker_window(slash_completion_count(SLASH_REGISTRY, "/mo"), 0, 6);
    let command_width = slash_completion_command_column_width(SLASH_REGISTRY, "/mo", window);
    let command = compose_slash_completion_option_row(
        &theme,
        SLASH_REGISTRY,
        "/mo",
        0,
        true,
        CompletionRowLayout {
            start_col: 1,
            command_width,
            width: 30,
        },
    );
    assert!(command.contains("/model"));
    assert!(visible_width_ignoring_ansi(&command) <= 30);

    let skills = [skill(
        "trogonai-test-strategy",
        "coverage help",
        SkillSource::GlobalCodex,
    )];
    let skill_row = compose_mixed_slash_completion_option_row(
        &theme,
        SLASH_REGISTRY,
        "/trogonai-test",
        &skills,
        0,
        true,
        CompletionRowLayout {
            start_col: 1,
            command_width: 18,
            width: 50,
        },
    );
    assert!(skill_row.contains("trogonai-test-strategy"));
    assert!(skill_row.contains("codex"));
    assert!(visible_width_ignoring_ansi(&skill_row) <= 50);
}

#[test]
fn file_picker_preserves_distinguishing_path_segments_when_narrow() {
    let theme = RenderTheme::default();
    let first = search_result(
        "first-distinguishing-parent-with-long-name/shared-component-id-with-a-very-long-name.zig",
        CandidateKind::File,
        vec![],
    );
    let second = search_result(
        "second-distinguishing-parent-with-long-name/shared-component-id-with-a-very-long-name.zig",
        CandidateKind::File,
        vec![],
    );
    let first_row = compose_file_picker_option_row(&theme, 1, &first, false, 38);
    let second_row = compose_file_picker_option_row(&theme, 1, &second, false, 38);
    assert!(first_row.contains("first-"));
    assert!(second_row.contains("second"));
    assert!(first_row.contains("shared-component"));
    assert!(visible_width_ignoring_ansi(&first_row) <= 38);
    assert!(visible_width_ignoring_ansi(&second_row) <= 38);
}

#[test]
fn file_picker_restores_base_style_around_highlighted_spans() {
    let theme = RenderTheme::default();
    let item = search_result(
        "src/main",
        CandidateKind::Directory,
        vec![
            MatchSpan {
                byte_start: 4,
                byte_end: 5,
            },
            MatchSpan {
                byte_start: 6,
                byte_end: 7,
            },
        ],
    );
    let row = compose_file_picker_option_row(&theme, 1, &item, false, 40);
    assert!(row.ends_with(&format!("/{RESET_STYLE}")));
    assert!(row.contains(&format!("{BOLD_STYLE}m{RESET_STYLE}{}", theme.dim_style)));
    assert!(row.contains(&format!("{BOLD_STYLE}i{RESET_STYLE}{}", theme.dim_style)));
    assert_eq!(visible_width_ignoring_ansi(&row), visible_width(item.path) + 1);
}

#[test]
fn file_picker_clipping_keeps_combining_marks_attached() {
    let theme = RenderTheme::default();
    let item = search_result("zzabcd\u{301}e", CandidateKind::File, vec![]);
    let row = compose_file_picker_option_row(&theme, 1, &item, false, 6);
    assert!(row.contains("zzab…e"));
    assert!(!row.contains("…\u{301}"));
    assert!(visible_width_ignoring_ansi(&row) <= 6);

    let directory = search_result("deeply/nested", CandidateKind::Directory, vec![]);
    let tiny = compose_file_picker_option_row(&theme, 1, &directory, false, 1);
    assert!(tiny.contains('/'));
    assert_eq!(visible_width_ignoring_ansi(&tiny), 1);
}

#[test]
fn status_rows_align_to_the_active_picker_token() {
    let theme = RenderTheme::default();
    let row = compose_picker_status_row(
        &theme,
        PickerKind::ModelStage,
        ModelPickerStage::Fast,
        false,
        false,
        23,
        48,
    );
    assert!(row.contains("\x1b[23G"));
    assert!(row.contains("no matching mode"));
}

#[test]
fn onboarding_projects_choices_and_essential_copy_into_short_views() {
    let theme = RenderTheme::default();
    let view = PickerView {
        active: true,
        selected_choice: Some(Choice::Action(AcquisitionAction::Login)),
        include_skip: true,
        ..PickerView::default()
    };
    assert_eq!(auth_picker_row_count(&view), 18);
    let screen = (0..18)
        .map(|row| compose_auth_picker_row(&theme, &view, row, 18, 100))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(screen.contains("Welcome to TrogonAI Agent"));
    assert!(screen.contains("TrogonAI Agent can access AI models"));
    assert!(screen.contains("https://github.com/TrogonStack/trogonai"));
    assert!(screen.contains("Sign in with Vercel"));
    assert!(screen.contains("Add an API key"));

    let compact = (0..3)
        .map(|row| compose_auth_picker_row(&theme, &view, row, 3, 100))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(compact.contains("Sign in with Vercel"));
    assert!(compact.contains("Add an API key"));
    assert!(compact.contains("Sign in with Codex"));
}

#[test]
fn auth_picker_renders_team_queries_credentials_and_bounded_keys() {
    let theme = RenderTheme::default();
    let mut team = PickerView {
        active: true,
        active_source: Some(CredentialSource::StoredKey),
        stage: PickerStage::ChangeTeam,
        team_query: "example-internal-team",
        ..PickerView::default()
    };
    let header = compose_auth_picker_row(&theme, &team, 0, 2, 20);
    assert!(header.contains("nternal-team"));
    assert_eq!(auth_picker_query_cursor_column(&team, 20), Some(20));
    let no_matches = compose_auth_picker_row(&theme, &team, 1, 2, 80);
    assert!(no_matches.contains("No matching Vercel teams"));

    team.stage = PickerStage::SwitchCredential;
    team.available_sources = SourceSet::empty().with(CredentialSource::StoredKey);
    team.selected_choice = Some(Choice::Source(CredentialSource::StoredKey));
    let credential = compose_auth_picker_row(&theme, &team, 1, 2, 80);
    assert!(credential.contains("current"));

    let key = PickerView {
        active: true,
        stage: PickerStage::ApiKey,
        api_key_mask_count: 9,
        ..PickerView::default()
    };
    assert_eq!(auth_picker_row_count(&key), 4);
    let field = compose_auth_picker_row(&theme, &key, 1, 4, 80);
    assert_eq!(field.matches('•').count(), 9);
    let backend = compose_auth_picker_row(&theme, &key, 3, 4, 80);
    assert!(backend.contains(STORED_KEY_BACKEND_LABEL));
}

#[test]
fn sign_in_picker_renders_the_device_authorization_screen() {
    let theme = RenderTheme::default();
    let view = PickerView {
        active: true,
        stage: PickerStage::SignIn,
        sign_in: SignInSnapshot::polling("https://vercel.test/verify", "TEST-CODE"),
        ..PickerView::default()
    };
    let screen = (0..auth_picker_row_count(&view))
        .map(|row| compose_auth_picker_row(&theme, &view, row, 7, 100))
        .collect::<Vec<_>>()
        .join("\n");
    for expected in [
        "Sign in with Vercel",
        "Authorize with Vercel",
        "Code   TEST-CODE",
        "Waiting for authorization",
        "enter reopens browser · esc cancels",
    ] {
        assert!(screen.contains(expected));
    }
}

#[test]
fn sign_in_picker_names_the_provider_and_omits_the_code_row_for_a_browser_sign_in() {
    let theme = RenderTheme::default();
    let view = PickerView {
        active: true,
        stage: PickerStage::SignIn,
        sign_in: SignInSnapshot::awaiting_browser("Codex", "https://auth.test/authorize"),
        ..PickerView::default()
    };
    let screen = (0..auth_picker_row_count(&view))
        .map(|row| compose_auth_picker_row(&theme, &view, row, 7, 100))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(screen.contains("Sign in with Codex"));
    assert!(screen.contains("Authorize with Codex"));
    assert!(screen.contains("\x1b]8;;https://auth.test/authorize\x1b\\"));
    assert!(!screen.contains("Code   "));
}

fn skill(name: &str, description: &str, source: SkillSource) -> Skill {
    Skill::new(
        SkillName::new(name).expect("valid test skill name"),
        description.to_owned(),
        PathBuf::from(format!("/tmp/{name}")),
        source,
    )
}

const fn picker_space(terminal_rows: u16) -> PickerSpace {
    PickerSpace {
        terminal_rows,
        input_extra: 0,
        banner_rows: 0,
    }
}

fn search_result(path: &str, kind: CandidateKind, matched_spans: Vec<MatchSpan>) -> SearchResult<'_> {
    SearchResult {
        path,
        kind,
        matched_spans,
    }
}

#[test]
fn inline_picker_row_budget_reserves_transcript_space_and_caps_rows() {
    assert_eq!(
        inline_picker_row_budget(24, 2, 1),
        MAX_MODEL_PICKER_ROWS.saturating_add(2)
    );
    assert_eq!(inline_picker_row_budget(12, 0, 0), 2);
    assert_eq!(inline_picker_row_budget(10, 0, 0), 1);
    assert_eq!(INLINE_PICKER_COLUMN_GAP_WIDTH, 4);
}

#[test]
fn annotated_picker_rows_show_metadata_only_when_the_row_has_room() {
    let theme = RenderTheme::default();
    let wide = compose_picker_option_row_annotated(&theme, PickerKind::ModelStage, 23, "high", "default", true, 48);
    assert!(wide.contains("high"));
    assert!(wide.contains("default"));
    assert!(visible_width_ignoring_ansi(&wide) <= 48);

    let narrow = compose_picker_option_row_annotated(&theme, PickerKind::ModelStage, 23, "high", "default", true, 28);
    assert!(narrow.contains("high"));
    assert!(!narrow.contains("default"));
}

#[test]
fn provider_picker_status_labels_cover_loading_and_failure() {
    assert_eq!(
        provider_picker_status_label(ProviderPickerStage::Team, true, false),
        "loading teams..."
    );
    assert_eq!(
        provider_picker_status_label(ProviderPickerStage::Team, false, true),
        "unable to load teams"
    );
    let theme = RenderTheme::default();
    let row = compose_picker_status_row_with_provider(
        &theme,
        PickerKind::ProviderStage,
        ModelPickerStage::Model,
        ProviderPickerStage::Method,
        false,
        false,
        23,
        80,
    );
    assert!(row.contains("no matching sign-in methods"));
}

#[test]
fn prepared_slash_menu_matches_live_queries_and_reuses_layout() {
    let skills = [skill(
        "trogonai-test-strategy",
        "coverage help",
        SkillSource::GlobalCodex,
    )];
    let live = slash_menu_layout(SLASH_REGISTRY, "/trogonai-test", &skills, 0, 0, picker_space(24))
        .expect("skill and command matches");
    let prepared = prepare_slash_menu(SLASH_REGISTRY, "/trogonai-test", &skills);
    assert_eq!(prepared.command_count(), live.command_count);
    assert_eq!(prepared.result_count(), live.result_count);
    let prepared_layout = prepared_slash_menu_layout(&prepared, 0, 0, picker_space(24)).expect("prepared layout");
    assert_eq!(prepared_layout.row_count, live.row_count);
    assert_eq!(prepared_layout.window.rows(), live.window.rows());

    let columns = prepared_slash_menu_column_widths(&prepared, prepared_layout.window, true);
    let row = compose_prepared_slash_menu_option_row(
        &RenderTheme::default(),
        &prepared,
        prepared_layout.window.start(),
        SlashMenuRowLayout {
            selected: true,
            column_widths: columns,
            width: 60,
            include_metadata: true,
        },
    );
    assert!(row.contains("trogonai-test-strategy"));
    assert!(visible_width_ignoring_ansi(&row) <= 60);
}
