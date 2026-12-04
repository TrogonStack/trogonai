use trogonai_harness_text::width::visible_width_ignoring_ansi;

use super::*;
use trogonai_harness_commands::{SlashCatalogEntry, SlashKind, SlashRegistry};

mod constants;
use constants::HELP_MENU_TEST_SPECS;

fn help_menu_test_registry() -> SlashRegistry<'static> {
    SlashRegistry::new(&HELP_MENU_TEST_SPECS)
}

fn default_projection(registry: SlashRegistry<'_>) -> HelpMenuProjection<'_> {
    HelpMenuProjection {
        active: true,
        registry,
        ..HelpMenuProjection::default()
    }
}

#[test]
fn help_menu_places_descriptions_after_the_widest_matching_command() {
    let theme = RenderTheme::default();
    let registry = help_menu_test_registry();
    let projection = default_projection(registry);
    let rows = menu_row_count(projection, 160, 20);

    let header = compose_help_menu_row(&theme, projection, 0, 160, rows);
    assert!(header.contains("Commands 3"));

    let selected = compose_help_menu_row(&theme, projection, 2, 160, rows);
    assert!(selected.contains("/help"));
    assert!(!selected.contains('●'));
    assert!(selected.contains("show available slash commands"));
    assert!(!selected.contains('\n'));
    let description_start = selected
        .find("show available slash commands")
        .expect("description is rendered");
    assert_eq!(visible_width_ignoring_ansi(&selected[..description_start]), 13);

    let narrow_rows = menu_row_count(projection, 22, 20);
    assert_eq!(rows, narrow_rows);
    assert_eq!(description_column(projection, 22), 13);
    let narrow = compose_help_menu_row(&theme, projection, 2, 22, narrow_rows);
    assert!(narrow.contains("/help"));
    assert!(visible_width_ignoring_ansi(&narrow) <= 22);
    assert!(!narrow.contains('\n'));
}

#[test]
fn help_menu_keeps_a_four_column_gutter_after_command_names() {
    let theme = RenderTheme::default();
    static LONG_SPECS: [SlashSpec; 1] =
        [
            SlashSpec::new(SlashKind::Permissions, "/permissions").listed(SlashCatalogEntry::new(
                "/permissions [ask|auto|remember|revoke|full-access|reset]",
                "choose permission behavior",
                SlashPresentationCategory::Security,
            )),
        ];
    let projection = HelpMenuProjection {
        active: true,
        registry: SlashRegistry::new(&LONG_SPECS),
        ..HelpMenuProjection::default()
    };
    let rows = menu_row_count(projection, 160, 12);
    let item = compose_help_menu_row(&theme, projection, 2, 160, rows);

    let description_start = item
        .find("choose permission behavior")
        .expect("description is rendered");
    let description_col = visible_width_ignoring_ansi(&item[..description_start]);
    assert_eq!(description_col, 18);
    assert!(!item[..description_start].contains('…'));
    assert!(!item.contains("[ask"));
}

#[test]
fn help_menu_search_reports_empty_results() {
    let theme = RenderTheme::default();
    let registry = help_menu_test_registry();
    let projection = HelpMenuProjection {
        active: true,
        registry,
        query: "clipboard",
        ..HelpMenuProjection::default()
    };
    let rows = menu_row_count(projection, 80, 12);
    assert_eq!(rows, 3);

    let item = compose_help_menu_row(&theme, projection, 2, 80, rows);
    assert!(item.contains("/paste"));

    let empty_projection = HelpMenuProjection {
        active: true,
        registry,
        query: "no command can match this query",
        ..HelpMenuProjection::default()
    };
    let empty_rows = menu_row_count(empty_projection, 80, 12);
    let empty = compose_help_menu_row(&theme, empty_projection, empty_rows - 1, 80, empty_rows);
    assert!(empty.contains("No commands found."));
}

#[test]
fn help_menu_renders_category_tabs_in_the_header() {
    let theme = RenderTheme::default();
    let registry = help_menu_test_registry();
    let projection = default_projection(registry);
    let header = compose_help_menu_row(&theme, projection, 0, 120, 8);

    assert!(header.contains("Commands 3"));
    assert!(header.contains("[All]"));
    assert!(header.contains("General"));

    let command = compose_help_menu_row(&theme, projection, 2, 120, 8);
    assert!(command.contains("/help"));
    assert!(!command.contains("General"));
}

#[test]
fn help_menu_packs_filters_while_preserving_a_far_active_filter() {
    let theme = RenderTheme::default();
    let mut specs = [SlashSpec::new(SlashKind::Help, "/help").listed(SlashCatalogEntry::new(
        "/help",
        "show available slash commands",
        SlashPresentationCategory::General,
    )); 37];
    specs[specs.len() - 1] = SlashSpec::new(SlashKind::Help, "/help").listed(SlashCatalogEntry::new(
        "/help",
        "show available slash commands",
        SlashPresentationCategory::Product,
    ));
    let registry = SlashRegistry::new(&specs);

    let all_projection = HelpMenuProjection {
        active: true,
        registry,
        ..HelpMenuProjection::default()
    };
    let all_row = compose_help_menu_row(&theme, all_projection, 0, 100, 8);
    assert!(all_row.contains("[All]"));
    assert!(all_row.contains("General"));
    assert!(all_row.contains("Session"));
    assert!(all_row.contains('…'));

    let product_projection = HelpMenuProjection {
        active: true,
        category: Some(SlashPresentationCategory::Product),
        registry,
        ..HelpMenuProjection::default()
    };
    let product_row = compose_help_menu_row(&theme, product_projection, 0, 100, 8);
    assert!(product_row.contains("All"));
    assert!(product_row.contains("General"));
    assert!(product_row.contains('…'));
    assert!(product_row.contains("[Product]"));
}
