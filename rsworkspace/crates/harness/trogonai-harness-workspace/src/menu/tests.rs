use super::*;
use crate::root::WorkspaceRoot;

fn saved(path: &str) -> AdditionalDirectory {
    AdditionalDirectory::with_flags(WorkspaceRoot::new(path).expect("static root"), true, false)
}

fn from_command_line(path: &str) -> AdditionalDirectory {
    AdditionalDirectory::with_flags(WorkspaceRoot::new(path).expect("static root"), false, true)
}

#[test]
fn a_closed_menu_has_no_selection_and_nothing_to_move() {
    let mut menu = DirectoryMenu::closed();
    let entries = [saved("/tmp/saved-a")];

    assert!(!menu.is_open());
    assert_eq!(menu.selected_action(&entries), None);
    assert_eq!(menu.selected_row(&entries), None);
    assert!(!menu.step(MenuStep::Next, &entries));

    menu.open();
    assert!(menu.is_open());
    menu.close();
    assert_eq!(menu.selected_action(&entries), None);
}

#[test]
fn a_menu_opens_on_the_row_that_adds_a_directory() {
    let mut menu = DirectoryMenu::closed();
    let entries = [saved("/tmp/saved-a")];

    menu.open();
    assert_eq!(menu.selected_action(&entries), Some(MenuAction::Add));
    assert_eq!(menu.selected_row(&entries), Some(0));

    assert!(menu.step(MenuStep::Next, &entries));
    menu.open();
    assert_eq!(
        menu.selected_action(&entries),
        Some(MenuAction::Add),
        "opening again starts over rather than resuming where it was",
    );
}

#[test]
fn every_saved_directory_gets_a_row_that_withdraws_it_and_the_last_clears_them_all() {
    let entries = [saved("/tmp/saved-a"), saved("/tmp/saved-b")];
    let mut menu = DirectoryMenu::closed();
    menu.open();

    assert_eq!(DirectoryMenu::action_count(&entries), 4);
    assert_eq!(DirectoryMenu::row_count(&entries), 4);

    let walked: Vec<MenuAction<'_>> = (0..5)
        .map(|_| {
            let action = menu.selected_action(&entries).expect("an open menu");
            menu.step(MenuStep::Next, &entries);
            action
        })
        .collect();
    assert_eq!(
        walked,
        [
            MenuAction::Add,
            MenuAction::Remove(Path::new("/tmp/saved-a")),
            MenuAction::Remove(Path::new("/tmp/saved-b")),
            MenuAction::Clear,
            MenuAction::Add,
        ],
        "the last row wraps back to the first",
    );
}

#[test]
fn a_directory_the_launch_asked_for_is_shown_and_cannot_be_withdrawn() {
    let entries = [from_command_line("/tmp/launch-only"), saved("/tmp/saved")];
    let mut menu = DirectoryMenu::closed();
    menu.open();

    assert_eq!(DirectoryMenu::action_count(&entries), 3);
    assert_eq!(
        DirectoryMenu::row_count(&entries),
        4,
        "it takes a row of its own even though nothing can be chosen there",
    );

    assert!(menu.step(MenuStep::Next, &entries));
    assert_eq!(
        menu.selected_action(&entries),
        Some(MenuAction::Remove(Path::new("/tmp/saved"))),
    );
    assert_eq!(
        menu.selected_row(&entries),
        Some(2),
        "the second action is the third row, because the launch directory is between them",
    );

    assert!(menu.step(MenuStep::Next, &entries));
    assert_eq!(menu.selected_action(&entries), Some(MenuAction::Clear));
    assert_eq!(menu.selected_row(&entries), Some(3));
}

#[test]
fn a_session_with_nothing_saved_offers_only_adding() {
    let entries = [from_command_line("/tmp/launch-only")];
    let mut menu = DirectoryMenu::closed();
    menu.open();

    assert_eq!(DirectoryMenu::action_count(&entries), 1);
    assert_eq!(DirectoryMenu::row_count(&entries), 2);
    assert!(menu.step(MenuStep::Next, &entries));
    assert_eq!(
        menu.selected_action(&entries),
        Some(MenuAction::Add),
        "one action means every step lands back on it",
    );
    assert_eq!(menu.selected_row(&entries), Some(0));
}

#[test]
fn a_menu_with_no_directories_at_all_still_offers_adding_one() {
    let mut menu = DirectoryMenu::closed();
    menu.open();

    assert_eq!(DirectoryMenu::action_count(&[]), 1);
    assert_eq!(DirectoryMenu::row_count(&[]), 1);
    assert_eq!(menu.selected_action(&[]), Some(MenuAction::Add));
    assert_eq!(menu.selected_row(&[]), Some(0));
}

#[test]
fn stepping_backward_wraps_to_the_last_row() {
    let entries = [saved("/tmp/saved-a")];
    let mut menu = DirectoryMenu::closed();
    menu.open();

    assert!(menu.step(MenuStep::Previous, &entries));
    assert_eq!(menu.selected_action(&entries), Some(MenuAction::Clear));
    assert!(menu.step(MenuStep::Previous, &entries));
    assert_eq!(
        menu.selected_action(&entries),
        Some(MenuAction::Remove(Path::new("/tmp/saved-a"))),
    );
    assert!(menu.step(MenuStep::Previous, &entries));
    assert_eq!(menu.selected_action(&entries), Some(MenuAction::Add));
}

#[test]
fn a_selection_kept_past_a_shorter_list_still_names_a_row_that_exists() {
    let entries = [saved("/tmp/saved-a"), saved("/tmp/saved-b")];
    let mut menu = DirectoryMenu::closed();
    menu.open();
    menu.step(MenuStep::Previous, &entries);
    assert_eq!(menu.selected_action(&entries), Some(MenuAction::Clear));

    let withdrawn = [saved("/tmp/saved-a")];
    assert_eq!(
        menu.selected_action(&withdrawn),
        Some(MenuAction::Add),
        "three rows became two, and the selection wraps rather than falling off",
    );
    assert_eq!(menu.selected_row(&withdrawn), Some(0));
}
