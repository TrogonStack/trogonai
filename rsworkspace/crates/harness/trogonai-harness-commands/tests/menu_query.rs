//! Public command picker query regressions.
use trogonai_harness_commands::{
    SLASH_REGISTRY,
    catalog::{HelpMenu, help_catalog_count},
    nth_slash_completion, slash_completion_count,
};
use trogonai_harness_types::MenuStep;

#[test]
fn abbreviated_command_query_selects_the_same_catalog_it_counts() {
    let registry = SLASH_REGISTRY;
    assert!(help_catalog_count(registry, "mdl") > 0);
    let mut menu = HelpMenu::default();
    menu.open();
    assert!(menu.selected_spec(registry, "mdl").is_some());
    menu.step(registry, "", MenuStep::Previous, 1);
    menu.reset_for_query();
    assert_eq!(menu.window_start(), 0);
    assert_eq!(menu.selected_index(), 0);
    assert!(menu.selected_spec(registry, "mdl").is_some());
}

#[test]
fn fuzzy_slash_completion_keeps_alias_and_hidden_command_boundaries() {
    assert_eq!(nth_slash_completion(SLASH_REGISTRY, "/mdl", 0), Some("/model"));
    assert_eq!(nth_slash_completion(SLASH_REGISTRY, "/IMG", 0), Some("/img"));
    assert_eq!(slash_completion_count(SLASH_REGISTRY, "/plug"), 0);
}
