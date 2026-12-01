use super::*;

fn composing(text: &str) -> Composer {
    let mut composer = Composer::new();
    composer.set_text(text);
    composer
}

#[test]
fn the_word_after_the_model_command_is_what_the_picker_is_asked() {
    let pickers = Pickers::new();
    let composer = composing("/model gpt");

    let query = pickers.active_model_picker_query(&composer).unwrap();

    assert_eq!(query.stage(), ModelPickerStage::Model);
    assert_eq!(query.query(), "gpt");
    assert_eq!(query.token_start(), "/model ".len());
}

#[test]
fn a_path_inside_a_bracket_is_still_a_path() {
    let pickers = Pickers::new();
    let composer = composing("open (@src/main.rs");

    let query = pickers.active_file_picker_query(&composer).unwrap();

    assert_eq!(query.query(), "src/main.rs");
    assert_eq!(query.at_offset(), "open (".len());
    assert!(!query.is_quoted());
}

#[test]
fn an_at_sign_inside_a_word_does_not_start_a_second_path() {
    let pickers = Pickers::new();
    let composer = composing("@./scoped/@types");

    let query = pickers.active_file_picker_query(&composer).unwrap();

    assert_eq!(query.query(), "./scoped/@types");
    assert_eq!(query.at_offset(), 0);
}

#[test]
fn a_quoted_path_stays_open_across_the_spaces_in_it() {
    let pickers = Pickers::new();
    let composer = composing("@\"./space dir/item");

    let query = pickers.active_file_picker_query(&composer).unwrap();

    assert!(query.is_quoted());
    assert_eq!(query.query(), "./space dir/item");
    assert_eq!(query.token_start(), "@\"".len());
}

#[test]
fn a_path_that_was_finished_with_a_space_is_no_longer_being_typed() {
    let pickers = Pickers::new();

    assert!(
        pickers
            .active_file_picker_query(&composing("@~/Downloads/file.txt "))
            .is_none()
    );
    assert!(pickers.active_file_picker_query(&composing("plain text")).is_none());
}

#[test]
fn a_bare_at_sign_asks_for_everything() {
    let pickers = Pickers::new();
    let composer = composing("@");

    let query = pickers.active_file_picker_query(&composer).unwrap();

    assert_eq!(query.query(), "");
    assert_eq!(query.at_offset(), 0);
    assert_eq!(query.token_start(), 1);
}

#[test]
fn a_model_command_is_never_read_as_a_path() {
    let pickers = Pickers::new();
    let composer = composing("/model @provider");

    assert!(pickers.active_model_picker_query(&composer).is_some());
    assert!(pickers.active_file_picker_query(&composer).is_none());
    assert_eq!(
        pickers.inline_picker_trigger_kind(&composer),
        Some(InlinePickerKind::Model)
    );
}

#[test]
fn a_dollar_token_after_a_space_names_a_skill() {
    let pickers = Pickers::new();
    let composer = composing("explain $man");

    let query = pickers.active_inline_skill_query(&composer).unwrap();

    assert_eq!(query.query(), "man");
    assert_eq!(query.dollar_offset(), "explain ".len());
    assert_eq!(query.token_start(), "explain $".len());
    assert_eq!(
        pickers.inline_picker_trigger_kind(&composer),
        Some(InlinePickerKind::Skill)
    );
}

#[test]
fn a_slash_token_after_other_words_names_a_command() {
    let pickers = Pickers::new();
    let composer = composing("explain /he");

    assert_eq!(pickers.active_inline_slash_query(&composer).unwrap().prefix(), "/he");
    assert_eq!(
        pickers.inline_picker_trigger_kind(&composer),
        Some(InlinePickerKind::Slash)
    );
}

#[test]
fn a_token_that_opens_the_line_is_not_an_inline_one() {
    let pickers = Pickers::new();

    assert!(pickers.active_inline_skill_query(&composing("$man")).is_none());
    assert!(pickers.active_inline_slash_query(&composing("/he")).is_none());
    assert!(pickers.active_inline_slash_query(&composing("  /he")).is_none());
    assert_eq!(
        pickers.inline_picker_trigger_kind(&composing("\n   /")),
        Some(InlinePickerKind::Slash)
    );
}

#[test]
fn an_unfinished_token_the_cursor_left_behind_is_not_a_query() {
    let pickers = Pickers::new();
    let mut composer = composing("explain $managed later");
    assert!(composer.set_cursor("explain $man".len()));

    assert!(pickers.active_inline_skill_query(&composer).is_none());

    let mut slash = composing("explain /help later");
    assert!(slash.set_cursor("explain /he".len()));

    assert!(pickers.active_inline_slash_query(&slash).is_none());
}

#[test]
fn a_token_with_nothing_typed_after_its_sigil_asks_nothing() {
    let pickers = Pickers::new();

    assert!(pickers.active_inline_skill_query(&composing("explain $")).is_none());
    assert!(pickers.active_inline_slash_query(&composing("explain /")).is_none());
    assert!(pickers.active_inline_skill_query(&composing("explain$man")).is_none());
    assert!(pickers.active_inline_slash_query(&composing("explain/he")).is_none());
}

#[test]
fn a_dismissal_lasts_until_the_text_stops_asking_for_what_was_closed() {
    let mut pickers = Pickers::new();

    pickers.dismiss_inline_picker(InlinePickerKind::Skill);
    assert!(
        pickers
            .active_inline_skill_query(&composing("use $blueprint"))
            .is_none()
    );

    pickers.reconcile_inline_picker_after_edit(&composing("use $blueprintx"));
    assert!(pickers.is_inline_picker_dismissed(InlinePickerKind::Skill));

    pickers.reconcile_inline_picker_after_edit(&composing("use blueprint "));
    assert!(!pickers.is_inline_picker_dismissed(InlinePickerKind::Skill));
}

#[test]
fn a_dismissed_file_picker_recovers_once_the_path_is_gone() {
    let mut pickers = Pickers::new();
    let quoted = composing("@\"./space dir/item");

    pickers.dismiss_inline_picker(InlinePickerKind::File);
    assert!(pickers.active_file_picker_query(&quoted).is_none());

    pickers.reconcile_inline_picker_after_edit(&composing("@\"./space dir/item.txt"));
    assert!(pickers.is_inline_picker_dismissed(InlinePickerKind::File));

    pickers.reconcile_inline_picker_after_edit(&composing("plain text"));
    assert!(!pickers.is_inline_picker_dismissed(InlinePickerKind::File));
}

#[test]
fn the_effort_stage_reads_the_word_after_the_model() {
    let mut pickers = Pickers::new();
    pickers.begin_model_picker_flow("openai/gpt-5", 2, false, ModelPickerStage::Effort);
    let composer = composing("/model openai/gpt-5 hi");

    let query = pickers.active_model_picker_query(&composer).unwrap();

    assert_eq!(query.stage(), ModelPickerStage::Effort);
    assert_eq!(query.query(), "hi");
    assert_eq!(query.token_start(), "/model openai/gpt-5 ".len());
}

#[test]
fn the_fast_stage_reads_the_word_after_the_effort() {
    let mut pickers = Pickers::new();
    pickers.begin_model_picker_flow("openai/gpt-5", 2, true, ModelPickerStage::Fast);
    let composer = composing("/model openai/gpt-5 high fa");

    let query = pickers.active_model_picker_query(&composer).unwrap();

    assert_eq!(query.stage(), ModelPickerStage::Fast);
    assert_eq!(query.query(), "fa");
    assert_eq!(query.token_start(), "/model openai/gpt-5 high ".len());
}

#[test]
fn a_later_stage_answers_nothing_once_its_model_is_no_longer_in_the_line() {
    let mut pickers = Pickers::new();
    pickers.begin_model_picker_flow("openai/gpt-5", 2, false, ModelPickerStage::Effort);

    assert!(
        pickers
            .active_model_picker_query(&composing("/model anthropic/opus high"))
            .is_none()
    );
    assert!(pickers.has_pending_model_picker_selection());
    assert_eq!(pickers.pending_model(), "openai/gpt-5");
}

#[test]
fn entering_the_flow_again_replaces_what_was_chosen_before() {
    let mut pickers = Pickers::new();
    pickers.begin_model_picker_flow("openai/gpt-5", 2, false, ModelPickerStage::Effort);

    let chosen = pickers.pending_model().to_owned();
    pickers.begin_model_picker_flow(&chosen, 3, true, ModelPickerStage::Fast);

    assert_eq!(pickers.stage(), ModelPickerStage::Fast);
    assert_eq!(pickers.pending_model(), "openai/gpt-5");
    assert_eq!(pickers.selected_model_picker_effort_index(), 3);
    assert_eq!(pickers.fast_highlight().row(), 1);
}

#[test]
fn leaving_the_flow_forgets_the_model_and_every_stages_place() {
    let mut pickers = Pickers::new();
    pickers.begin_model_picker_flow("openai/gpt-5", 2, true, ModelPickerStage::Fast);
    pickers.model_highlight_mut().select(5);

    pickers.clear_model_picker_flow();

    assert_eq!(pickers.stage(), ModelPickerStage::Model);
    assert!(!pickers.has_pending_model_picker_selection());
    assert_eq!(pickers.selected_model_picker_effort_index(), 0);
    assert_eq!(pickers.fast_highlight().row(), 0);
    assert_eq!(pickers.model_highlight(), Highlight::default());
}

#[test]
fn only_the_showing_stage_is_sent_back_to_its_first_row() {
    let mut pickers = Pickers::new();
    pickers.begin_model_picker_flow("openai/gpt-5", 4, false, ModelPickerStage::Effort);
    pickers.model_highlight_mut().select(7);

    pickers.reset_active_completion_index();

    assert_eq!(pickers.selected_model_picker_effort_index(), 0);
    assert_eq!(pickers.model_highlight().row(), 7);
}

#[test]
fn active_completion_reset_covers_model_and_provider_pickers() {
    let mut pickers = Pickers::new();
    pickers.begin_model_picker_flow("openai/gpt-5", 4, false, ModelPickerStage::Effort);
    pickers.begin_provider_picker_flow("vercel", "account", ProviderPickerStage::Team);
    pickers.effort_highlight_mut().scroll_to(2);
    let team = pickers
        .provider_highlight_mut(ProviderPickerStage::Team)
        .expect("the team stage has a list");
    team.select(6);
    team.scroll_to(3);

    pickers.reset_active_completion_index();

    assert_eq!(pickers.effort_highlight(), Highlight::default());
    assert_eq!(
        pickers.provider_highlight(ProviderPickerStage::Team),
        Some(Highlight::default())
    );
}

#[test]
fn an_episode_ends_the_dismissal_and_the_slash_lists_place_together() {
    let mut pickers = Pickers::new();
    pickers.dismiss_inline_picker(InlinePickerKind::Slash);
    pickers.slash_highlight_mut().select(6);
    pickers.slash_highlight_mut().scroll_to(4);

    pickers.reset_inline_picker_episode();

    assert!(!pickers.is_inline_picker_dismissed(InlinePickerKind::Slash));
    assert_eq!(pickers.slash_highlight(), Highlight::default());
}

#[test]
fn the_first_file_picker_episode_is_the_only_one_reported_as_first() {
    let mut pickers = Pickers::new();

    assert!(pickers.note_file_picker_episode());
    assert!(!pickers.note_file_picker_episode());
}

#[test]
fn labels_are_matched_ignoring_case_and_surrounding_spaces() {
    let options = ["High", "xhigh", "max"];

    let matched: Vec<&str> = matching_labels(" H ", options).collect();

    assert_eq!(matched, ["High", "xhigh"]);
    assert_eq!(matching_labels(" max ", options).collect::<Vec<_>>(), ["max"]);
    assert_eq!(matching_labels("", options).count(), options.len());
}

#[test]
fn a_bare_model_command_is_only_bare_with_the_cursor_after_it() {
    assert!(is_bare_model_command_at_cursor(&composing("  /MODEL")));
    assert!(!is_bare_model_command_at_cursor(&composing("/model ")));

    let mut composer = composing("/model");
    assert!(composer.set_cursor(3));
    assert!(!is_bare_model_command_at_cursor(&composer));
    assert!(Pickers::new().is_model_shaped_input(&composing("/model gpt")));
}

#[test]
fn a_model_command_on_a_later_line_is_read_as_a_slash_command() {
    let pickers = Pickers::new();
    let composer = composing("\n/model gpt");

    assert!(pickers.active_model_picker_query(&composer).is_none());
    assert_eq!(
        pickers.inline_picker_trigger_kind(&composer),
        Some(InlinePickerKind::Slash)
    );
}

#[test]
fn mcp_arguments_stay_literal_while_ordinary_file_queries_remain_eligible() {
    let pickers = Pickers::new();
    for input in [
        "/mcp add memory npx -y @modelcontextprotocol/server-memory@2026.8.31",
        " \t/mcp\tadd memory npx @scope/package",
        "\n/mcp add memory npx @scope/package",
    ] {
        let composer = composing(input);
        assert!(pickers.active_file_picker_query(&composer).is_none());
        assert_ne!(
            pickers.inline_picker_trigger_kind(&composer),
            Some(InlinePickerKind::File)
        );
        let mut mid_edit = composing(input);
        assert!(mid_edit.set_cursor(input.len() - 1));
        assert!(pickers.active_file_picker_query(&mid_edit).is_none());
    }

    for input in [
        "read @src/main.zig",
        "/mcpx @src/main.zig",
        "explain /mcp @src/main.zig",
        "/review @src/main.zig",
    ] {
        let composer = composing(input);
        assert_eq!(
            pickers.active_file_picker_query(&composer).unwrap().query(),
            "src/main.zig"
        );
        assert_eq!(
            pickers.inline_picker_trigger_kind(&composer),
            Some(InlinePickerKind::File)
        );
    }
}

#[test]
fn mcp_argument_edits_and_history_do_not_retain_file_picker_ownership() {
    let mut pickers = Pickers::new();
    pickers.dismiss_inline_picker(InlinePickerKind::File);
    let mut composer = composing("/mcp add memory npx @scope/package");
    pickers.reconcile_inline_picker_after_edit(&composer);
    assert!(!pickers.is_inline_picker_suppressed(InlinePickerKind::File));
    pickers.reset_inline_picker_for_history_recall(&composer);
    assert!(pickers.active_file_picker_query(&composer).is_none());
    assert_ne!(
        pickers.inline_picker_trigger_kind(&composer),
        Some(InlinePickerKind::File)
    );

    composer = composing("read @scope/package");
    pickers.reconcile_inline_picker_after_edit(&composer);
    assert_eq!(
        pickers.active_file_picker_query(&composer).unwrap().query(),
        "scope/package"
    );
}

#[test]
fn provider_picker_opens_on_both_command_aliases_and_keeps_the_typed_one() {
    let pickers = Pickers::new();
    for prefix in PROVIDER_PICKER_PREFIXES {
        let composer = composing(prefix);
        let query = pickers.active_provider_picker_query(&composer).unwrap();
        assert_eq!(query.stage(), ProviderPickerStage::Provider);
        assert_eq!(query.prefix(), prefix);
        assert_eq!(query.query(), "");
        assert_eq!(query.token_start(), prefix.len());
        assert_eq!(
            pickers.inline_picker_trigger_kind(&composer),
            Some(InlinePickerKind::Provider)
        );
    }

    let composer = composing("/provider gro");
    assert_eq!(pickers.active_provider_picker_query(&composer).unwrap().query(), "gro");
}

#[test]
fn provider_picker_columns_anchor_under_the_argument_they_belong_to() {
    let mut pickers = Pickers::new();
    pickers.begin_provider_picker_flow("vercel", "", ProviderPickerStage::Method);
    let composer = composing("/provider vercel ");
    let method = pickers.active_provider_picker_query(&composer).unwrap();
    assert_eq!(method.stage(), ProviderPickerStage::Method);
    assert_eq!(method.token_start(), "/provider vercel ".len());
    assert_eq!(method.query(), "");

    pickers.begin_provider_picker_flow("vercel", "account", ProviderPickerStage::Team);
    let composer = composing("/provider vercel account acme");
    let team = pickers.active_provider_picker_query(&composer).unwrap();
    assert_eq!(team.stage(), ProviderPickerStage::Team);
    assert_eq!(team.token_start(), "/provider vercel account ".len());
    assert_eq!(team.query(), "acme");

    let composer = composing("/provider codex account acme");
    assert!(pickers.active_provider_picker_query(&composer).is_none());
}

#[test]
fn provider_picker_takes_the_composer_back_from_the_file_and_slash_pickers() {
    let mut pickers = Pickers::new();
    let composer = composing("/provider @vercel");
    assert!(pickers.active_provider_picker_query(&composer).is_some());
    assert!(pickers.active_file_picker_query(&composer).is_none());

    pickers.dismiss_inline_picker(InlinePickerKind::Provider);
    assert!(pickers.active_provider_picker_query(&composer).is_none());
}

#[test]
fn clearing_the_provider_picker_flow_returns_the_picker_to_the_provider_column() {
    let mut pickers = Pickers::new();
    pickers.begin_provider_picker_flow("vercel", "account", ProviderPickerStage::Team);
    pickers
        .provider_highlight_mut(ProviderPickerStage::Team)
        .expect("team column")
        .select(3);
    assert!(pickers.has_pending_provider_picker_selection());

    pickers.clear_provider_picker_flow();

    assert_eq!(pickers.provider_stage(), ProviderPickerStage::Provider);
    assert_eq!(
        pickers.provider_highlight(ProviderPickerStage::Team),
        Some(Highlight::default())
    );
    assert!(!pickers.has_pending_provider_picker_selection());
}

#[test]
fn annotation_filtering_keeps_labels_and_annotations_aligned() {
    let mut labels = ["vercel", "codex", "grok"];
    let mut annotations = ["current", "", ""];

    assert_eq!(filter_annotated_labels("", &mut labels, &mut annotations, 3), 3);

    let count = filter_annotated_labels("ok", &mut labels, &mut annotations, 3);
    assert_eq!(count, 1);
    assert_eq!(labels[0], "grok");
    assert_eq!(annotations[0], "");
}

#[test]
fn editing_a_committed_token_degrades_the_provider_picker_to_the_provider_column() {
    let mut pickers = Pickers::new();
    pickers.begin_provider_picker_flow("vercel", "", ProviderPickerStage::Method);
    let composer = composing("/provider verc");
    pickers.reconcile_inline_picker_after_edit(&composer);

    let query = pickers.active_provider_picker_query(&composer).unwrap();
    assert_eq!(query.stage(), ProviderPickerStage::Provider);
    assert_eq!(query.query(), "verc");

    pickers.begin_provider_picker_flow("vercel", "", ProviderPickerStage::Method);
    let composer = composing("hello world");
    pickers.reconcile_inline_picker_after_edit(&composer);
    assert_eq!(pickers.provider_stage(), ProviderPickerStage::Method);
}

#[test]
fn committed_tokens_only_match_at_word_boundaries() {
    let mut pickers = Pickers::new();
    pickers.begin_provider_picker_flow("vercel", "", ProviderPickerStage::Method);
    let composer = composing("/provider vercelfoo bar");
    assert!(pickers.raw_provider_picker_query(&composer).is_none());

    pickers.reconcile_inline_picker_after_edit(&composer);
    assert_eq!(pickers.provider_stage(), ProviderPickerStage::Provider);
}
