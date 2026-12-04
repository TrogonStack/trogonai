use trogonai_harness_config::{Menu as SettingsMenu, SoundLevel};
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_gateway::Capabilities;
use trogonai_harness_text::width::visible_width_ignoring_ansi;
use trogonai_harness_types::{ModelId, ReasoningEffort};

use super::*;
use crate::footer_render_input::{ModelMenuItem, model_menu_projection, settings_menu_projection};

fn test_snapshot() -> Snapshot {
    Snapshot {
        model: Some(ModelId::new("zai/glm-5.2").expect("non-empty")),
        effort: ReasoningEffort::Auto,
        fast_mode: true,
        permission_mode: PermissionMode::Ask,
        statusline_context: true,
        startup_scrollback: true,
        prompt_history: true,
        sound_level: SoundLevel::On,
        ..Snapshot::default()
    }
}

fn test_projection() -> SettingsMenuProjection {
    let mut projection = settings_menu_projection(&SettingsMenu::default(), test_snapshot(), "");
    projection.active = true;
    projection
}

#[test]
fn settings_menu_renders_each_setting_on_one_row_at_wide_and_narrow_widths() {
    let theme = RenderTheme::default();
    let projection = test_projection();
    let wide_rows = menu_row_count(&projection, 100, 40);
    assert_eq!(wide_rows, 16);

    let header = compose_settings_menu_row(&theme, &projection, 0, 100, wide_rows);
    assert!(header.contains("Settings"));

    let item = compose_settings_menu_row(&theme, &projection, 2, 100, wide_rows);
    assert!(item.contains("Status line context"));
    assert!(item.contains("on"));
    assert!(!item.contains("Show context usage"));
    assert!(!item.contains('\n'));
    assert!(visible_width_ignoring_ansi(&item) <= 100);

    let compact_rows = menu_row_count(&projection, 100, 4);
    let compact_item = compose_settings_menu_row(&theme, &projection, 2, 100, compact_rows);
    assert!(compact_item.contains("Status line context"));
    assert!(compact_item.contains("on"));

    let narrow_rows = menu_row_count(&projection, 24, 40);
    assert_eq!(narrow_rows, 16);
    let narrow_item = compose_settings_menu_row(&theme, &projection, 2, 24, narrow_rows);
    assert!(narrow_item.contains("Status line"));
    assert!(visible_width_ignoring_ansi(&narrow_item) <= 24);
}

#[test]
fn settings_menu_values_follow_the_widest_matching_setting_label() {
    let theme = RenderTheme::default();
    let projection = test_projection();
    let rows = menu_row_count(&projection, 100, 40);

    let short = compose_settings_menu_row(&theme, &projection, 3, 100, rows);
    let long = compose_settings_menu_row(&theme, &projection, 9, 100, rows);

    let short_start = short.find("off").expect("the statusline value");
    let long_start = long.find("zai/glm-5.2").expect("the model value");
    let short_column = visible_width_ignoring_ansi(&short[..short_start]);
    let long_column = visible_width_ignoring_ansi(&long[..long_start]);
    assert_eq!(short_column, long_column);
    // After the widest label, "Status line plan limits".
    assert_eq!(long_column, 29);

    let mut filtered = settings_menu_projection(&SettingsMenu::default(), test_snapshot(), "sound");
    filtered.active = true;
    let filtered_rows = menu_row_count(&filtered, 100, 40);
    let filtered = compose_settings_menu_row(&theme, &filtered, 2, 100, filtered_rows);
    let filtered_start = filtered.find("off").expect("the sound value");
    assert_eq!(visible_width_ignoring_ansi(&filtered[..filtered_start]), 17);
}

#[test]
fn settings_model_choices_remain_visible_within_the_inline_row_budget() {
    let theme = RenderTheme::default();
    let models: &'static [ModelMenuItem] = Box::leak(Box::new([
        ModelMenuItem {
            id: ModelId::new("provider/one").expect("valid"),
            capabilities: Capabilities::default(),
        },
        ModelMenuItem {
            id: ModelId::new("provider/two").expect("valid"),
            capabilities: Capabilities::default(),
        },
        ModelMenuItem {
            id: ModelId::new("provider/three").expect("valid"),
            capabilities: Capabilities::default(),
        },
    ]));
    let mut projection = test_projection();
    projection.selected_index = 4;
    projection.models = model_menu_projection(crate::footer_render_input::ModelMenuSource {
        active: true,
        load_state: crate::footer_render_input::ModelMenuLoadState::Ready,
        catalog_state: Default::default(),
        items: models,
        provider_index: 0,
        selected_index: 0,
        window_start: 0,
        query: "",
        options: None,
    });
    let row_budget = 8_u16;
    let rows = menu_row_count(&projection, 100, row_budget);
    let mut found_model = false;
    for row_index in 0..rows {
        let row = compose_settings_menu_row(&theme, &projection, row_index, 100, rows);
        if row.contains("provider/one") {
            found_model = true;
        }
    }
    assert!(found_model);
}

#[test]
fn settings_menu_header_shows_category_tabs_and_flat_body() {
    let theme = RenderTheme::default();
    let projection = test_projection();
    let width = 120_u16;
    let row_budget = 16_u16;
    let rows = menu_row_count(&projection, width, row_budget);
    assert_eq!(rows, row_budget);

    let header = compose_settings_menu_row(&theme, &projection, 0, width, rows);
    assert!(header.contains("Settings 14"));
    assert!(header.contains("[All]"));
    assert!(header.contains("Interface"));

    let item = compose_settings_menu_row(&theme, &projection, 2, width, rows);
    assert!(item.contains("Status line context"));
    assert!(!item.contains("Interface"));

    let last = compose_settings_menu_row(&theme, &projection, rows - 1, width, rows);
    assert!(last.contains("Prompt history"));
}
