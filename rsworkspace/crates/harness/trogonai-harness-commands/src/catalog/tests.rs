use super::*;
use crate::fixture::slash_registry;
use crate::spec::SlashKind;

#[test]
fn catalog_holds_only_the_listed_commands() {
    let registry = slash_registry();
    let listed = registry.commands().iter().filter(|spec| spec.catalog.is_some()).count();
    assert_eq!(help_catalog_count(registry, ""), listed);
    assert_eq!(
        help_catalog_category_count(registry, "", SlashPresentationCategory::Model),
        2
    );
    assert_eq!(
        help_catalog_category_count(registry, "", SlashPresentationCategory::Workspace),
        0
    );
}

#[test]
fn catalog_runs_through_the_categories_in_order() {
    let registry = slash_registry();
    let first = help_catalog_spec_at(registry, "", 0).expect("the catalog is not empty");
    assert_eq!(first.kind, SlashKind::Help);
    let categories: Vec<SlashPresentationCategory> = (0..help_catalog_count(registry, ""))
        .filter_map(|index| help_catalog_spec_at(registry, "", index))
        .filter_map(|spec| spec.catalog.map(|entry| entry.category))
        .collect();
    let mut sorted = categories.clone();
    sorted.sort_by_key(|category| {
        SlashPresentationCategory::ALL
            .iter()
            .position(|candidate| candidate == category)
            .expect("every category is in ALL")
    });
    assert_eq!(categories, sorted);
    assert!(help_catalog_spec_at(registry, "", categories.len()).is_none());
}

#[test]
fn a_query_searches_every_word_of_every_field() {
    let registry = slash_registry();
    assert_eq!(help_catalog_count(registry, "model"), 2);
    assert_eq!(help_catalog_count(registry, "MODEL"), 2);
    assert_eq!(help_catalog_count(registry, "model list"), 1);
    assert_eq!(help_catalog_count(registry, "media"), 2);
    assert_eq!(help_catalog_count(registry, "/exit"), 1);
    assert_eq!(help_catalog_count(registry, "nothing at all"), 0);
    assert_eq!(help_catalog_count(registry, "   "), help_catalog_count(registry, ""));
}

#[test]
fn a_closed_menu_does_not_move() {
    let registry = slash_registry();
    let mut menu = HelpMenu::default();
    assert!(!menu.is_active());
    assert!(!menu.step(registry, "", MenuStep::Next, 5));
    assert_eq!(menu.selected_index(), 0);
}

#[test]
fn menu_selection_wraps_and_follows_the_filtered_catalog() {
    let registry = slash_registry();
    let total = help_catalog_count(registry, "");
    let mut menu = HelpMenu::default();
    menu.open();
    assert!(menu.is_active());

    assert!(menu.step(registry, "", MenuStep::Next, 3));
    assert_eq!(menu.selected_index(), 1);
    assert!(menu.step(registry, "", MenuStep::Previous, 3));
    assert_eq!(menu.selected_index(), 0);
    assert!(menu.step(registry, "", MenuStep::Previous, 3));
    assert_eq!(menu.selected_index(), total - 1);
    assert!(menu.window_start() > 0);
    assert!(menu.step(registry, "", MenuStep::Next, 3));
    assert_eq!(menu.selected_index(), 0);
    assert_eq!(menu.window_start(), 0);
}

#[test]
fn a_new_query_starts_the_browse_over() {
    let registry = slash_registry();
    let mut menu = HelpMenu::default();
    menu.open();
    assert!(menu.step(registry, "", MenuStep::Previous, 3));
    assert!(menu.window_start() > 0);

    menu.reset_for_query();
    assert_eq!(menu.selected_index(), 0);
    assert_eq!(menu.window_start(), 0);
    assert!(menu.is_active());

    let selected = menu
        .selected_spec(registry, "model")
        .expect("the query matches something");
    assert_eq!(selected.kind, SlashKind::Model);

    menu.close();
    assert!(!menu.is_active());
}

#[test]
fn a_query_that_matches_nothing_selects_nothing() {
    let registry = slash_registry();
    let mut menu = HelpMenu::default();
    menu.open();
    assert!(!menu.step(registry, "nothing at all", MenuStep::Next, 3));
    assert!(menu.selected_spec(registry, "nothing at all").is_none());
}

#[test]
fn category_filtering_counts_and_selects_within_one_heading() {
    let registry = slash_registry();
    assert_eq!(
        help_catalog_count_for_category(registry, Some(SlashPresentationCategory::Model), ""),
        help_catalog_category_count(registry, "", SlashPresentationCategory::Model)
    );
    assert_eq!(
        help_catalog_count_for_category(registry, None, ""),
        help_catalog_count(registry, "")
    );
    let model_only = help_catalog_spec_at_for_category(registry, Some(SlashPresentationCategory::Model), "", 0)
        .expect("the model heading is not empty");
    assert_eq!(model_only.kind, SlashKind::Model);
}

#[test]
fn cycling_categories_wraps_and_resets_the_browse() {
    let registry = slash_registry();
    let mut menu = HelpMenu::default();
    menu.open();
    assert!(menu.step(registry, "", MenuStep::Next, 3));
    assert!(menu.cycle_category(1));
    assert_eq!(menu.category(), Some(SlashPresentationCategory::General));
    assert_eq!(menu.selected_index(), 0);
    assert_eq!(menu.window_start(), 0);
    assert!(menu.cycle_category(-1));
    assert_eq!(menu.category(), None);
    assert!(!menu.cycle_category(0));
    assert!(menu.cycle_category(1));
    assert_eq!(menu.category(), Some(SlashPresentationCategory::General));
    menu.close();
    assert!(!menu.cycle_category(1));
}
