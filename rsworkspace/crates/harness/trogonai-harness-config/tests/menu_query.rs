//! Settings menu query selection acceptance.
use trogonai_harness_config::catalog::{Category, SettingId, Snapshot, filtered_count, item_at};
use trogonai_harness_config::menu::Menu;
use trogonai_harness_types::MenuStep;

#[test]
fn abbreviated_settings_queries_use_the_same_count_window_and_selected_item() {
    let snapshot = Snapshot::default();
    assert_eq!(filtered_count(&snapshot, Category::All, "prmm"), 1);
    assert_eq!(
        item_at(&snapshot, Category::All, "prmm", 0).unwrap().id,
        SettingId::PermissionMode
    );
    let mut menu = Menu::default();
    menu.open(false);
    menu.move_selection(&snapshot, "", MenuStep::Previous, 2);
    menu.reset_for_query();
    assert_eq!(
        menu.selected_item(&snapshot, "prmm").unwrap().id,
        SettingId::PermissionMode
    );
    assert_eq!(menu.window(&snapshot, "prmm", 2).start(), 0);
}
