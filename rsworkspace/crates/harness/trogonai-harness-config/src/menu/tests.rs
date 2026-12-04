use super::*;
use trogonai_harness_contracts::PermissionMode;

#[test]
fn a_closed_menu_holds_no_selection_and_answers_nothing() {
    let snapshot = Snapshot::default();
    let mut menu = statusline_menu();
    assert!(!menu.is_open());
    assert_eq!(menu.selected_choice(), None);
    assert_eq!(menu.selected_change(&snapshot), None);
    assert!(!menu.move_selection(MenuStep::Next));

    menu.open();
    assert!(menu.is_open());
    menu.close();
    assert_eq!(menu.selected_change(&snapshot), None);
}

#[test]
fn a_status_line_row_offers_the_state_it_is_not_in() {
    let mut snapshot = Snapshot::default();
    let mut menu = statusline_menu();
    menu.open();

    assert_eq!(menu.selected_change(&snapshot), Some(Change::StatuslineContext(true)));

    snapshot.statusline_context = true;
    assert_eq!(menu.selected_change(&snapshot), Some(Change::StatuslineContext(false)));

    assert!(menu.move_selection(MenuStep::Next));
    assert_eq!(menu.selected_change(&snapshot), Some(Change::StatuslineSession(true)));
}

#[test]
fn every_status_line_row_names_the_setting_it_changes() {
    let snapshot = Snapshot::default();
    for (index, choice) in STATUSLINE_CHOICES.iter().enumerate() {
        assert_eq!(choice.change(&snapshot).setting(), choice.setting, "row {index}");
    }
}

#[test]
fn a_fixed_menu_can_step_the_setting_under_its_selection() {
    let snapshot = Snapshot::default();
    let mut menu = statusline_menu();
    menu.open();
    assert_eq!(
        menu.cycle_selected(&snapshot, MenuStep::Next),
        Some(Change::StatuslineContext(true)),
        "nothing is shown by default, so the next state shows it"
    );
}

#[test]
fn the_settings_menu_moves_by_row_and_steps_by_category() {
    let snapshot = Snapshot::default();
    let mut menu = Menu::default();
    menu.open(true);
    assert!(menu.is_open());
    assert_eq!(menu.category(), Category::All);

    assert!(menu.move_selection(&snapshot, "", MenuStep::Next, 5));
    assert_eq!(
        menu.selected_item(&snapshot, "").expect("a row").id,
        SettingId::StatuslineSession
    );

    assert!(menu.cycle_category(MenuStep::Next));
    assert_eq!(menu.category(), Category::Interface);
    assert_eq!(menu.selected_index(), 0);

    assert_eq!(
        menu.cycle_selected(&snapshot, "", MenuStep::Previous),
        Some(Change::StatuslineContext(true))
    );
    assert_eq!(
        menu.cycle_selected(&snapshot, "", MenuStep::Next),
        Some(Change::StatuslineContext(true)),
        "two states make either direction the other one"
    );
}

#[test]
fn a_setting_with_nothing_to_cycle_reports_nothing() {
    let snapshot = Snapshot::default();
    let mut menu = Menu::default();
    menu.open(true);
    assert!(menu.cycle_category(MenuStep::Next));
    assert!(menu.cycle_category(MenuStep::Next));
    assert_eq!(menu.category(), Category::Agent);
    assert_eq!(
        menu.selected_item(&snapshot, "").expect("a row").id,
        SettingId::SessionTitles
    );
    assert!(menu.move_selection(&snapshot, "", MenuStep::Next, 5));
    assert_eq!(menu.selected_item(&snapshot, "").expect("a row").id, SettingId::Model);
    assert_eq!(menu.cycle_selected(&snapshot, "", MenuStep::Next), None);
}

#[test]
fn a_closed_settings_menu_neither_moves_nor_answers() {
    let snapshot = Snapshot::default();
    let mut menu = Menu::default();
    assert!(!menu.move_selection(&snapshot, "", MenuStep::Next, 5));
    assert!(!menu.cycle_category(MenuStep::Next));
    assert_eq!(menu.selected_item(&snapshot, ""), None);
}

#[test]
fn a_search_that_turns_nothing_up_leaves_the_selection_alone() {
    let snapshot = Snapshot::default();
    let mut menu = Menu::default();
    menu.open(true);
    assert!(!menu.move_selection(&snapshot, "no such setting", MenuStep::Next, 5));
    assert_eq!(menu.selected_index(), 0);
    assert_eq!(menu.selected_item(&snapshot, "no such setting"), None);
}

#[test]
fn the_window_follows_the_selection_down_the_list() {
    let snapshot = Snapshot::default();
    let mut menu = Menu::default();
    menu.open(true);
    let count = filtered_count(&snapshot, Category::All, "");
    for _ in 0..count {
        assert!(menu.move_selection(&snapshot, "", MenuStep::Next, 4));
        let window = menu.window(&snapshot, "", 4);
        assert!(
            window.end() <= count,
            "row {} put the window at {}..{}",
            menu.selected_index(),
            window.start(),
            window.end()
        );
        assert!(window.shows(menu.selected_index()));
    }
}

#[test]
fn a_window_widened_by_a_resize_still_ends_inside_the_list() {
    let snapshot = Snapshot::default();
    let count = filtered_count(&snapshot, Category::All, "");
    assert_eq!(count, 14, "the walk below is written for this many rows");

    let mut menu = Menu::default();
    menu.open(true);
    for _ in 0..count - 1 {
        assert!(menu.move_selection(&snapshot, "", MenuStep::Next, 4));
    }
    for _ in 0..3 {
        assert!(menu.move_selection(&snapshot, "", MenuStep::Previous, 4));
    }
    assert_eq!(menu.selected_index(), 10);
    assert_eq!(menu.window_start(), 10, "four rows showed the list's tail");

    assert!(
        menu.move_selection(&snapshot, "", MenuStep::Previous, 10),
        "the terminal grew and the next keystroke is drawn in ten rows"
    );
    assert_eq!(menu.selected_index(), 9);
    assert_eq!(
        menu.window_start(),
        4,
        "a start remembered from a narrower window has to be pulled back \
             before it is followed"
    );
    let window = menu.window(&snapshot, "", 10);
    assert_eq!(window.end(), count);
    assert!(window.shows(9));
}

#[test]
fn opening_the_menu_remembers_whether_output_was_being_restored() {
    let mut menu = Menu::default();
    menu.open(false);
    assert!(!menu.startup_scrollback());
    menu.open(true);
    assert!(menu.startup_scrollback());
}

#[test]
fn every_permission_mode_is_reachable_by_stepping() {
    let snapshot = Snapshot::default();
    let mut seen = Vec::new();
    let mut current = snapshot.permission_mode;
    for _ in 0..3 {
        let snapshot = Snapshot {
            permission_mode: current,
            ..Snapshot::default()
        };
        let Some(Change::PermissionMode(next)) = cycled(&snapshot, SettingId::PermissionMode, MenuStep::Next) else {
            unreachable!("permission mode always has options");
        };
        seen.push(next);
        current = next;
    }
    assert_eq!(
        seen,
        vec![PermissionMode::Auto, PermissionMode::Yolo, PermissionMode::Ask]
    );
}
