use super::*;
use crate::vertical::PreferredColumn;

fn editor_holding(text: &str) -> Editor {
    let mut editor = Editor::new();
    editor.composer_mut().set_text(text);
    editor
}

fn walk_to(editor: &mut Editor, at: usize, cells: usize, extend_selection: bool) {
    assert!(editor.vertical.apply_target_with_selection(
        &mut editor.composer,
        &editor.entities,
        Some(at),
        PreferredColumn::new(cells),
        extend_selection,
    ));
}

#[test]
fn reaching_for_a_selection_gives_up_the_column_being_aimed_at() {
    let mut editor = editor_holding("alpha beta");

    walk_to(&mut editor, 0, 4, false);
    assert!(editor.begin_selection(2));
    assert_eq!(editor.vertical().preferred_column(), None);

    walk_to(&mut editor, 6, 5, true);
    assert!(editor.extend_selection(usize::MAX));
    assert_eq!(editor.vertical().preferred_column(), None);
}

#[test]
fn a_drag_reaching_past_the_end_selects_up_to_the_end() {
    let mut editor = editor_holding("alpha beta");
    editor.begin_selection(2);

    assert!(editor.extend_selection(usize::MAX));
    let selection = editor.composer().selection().expect("selecting");
    assert_eq!((selection.start(), selection.end()), (2, "alpha beta".len()));
    assert_eq!(editor.selected_text(), Some("pha beta"));
}

#[test]
fn a_drag_back_to_where_it_started_leaves_nothing_selected() {
    let mut editor = editor_holding("alpha beta");
    editor.begin_selection(2);
    editor.extend_selection(usize::MAX);

    assert!(editor.extend_selection(2));
    editor.finish_selection();
    assert_eq!(editor.composer().selection(), None);
    assert_eq!(editor.selected_text(), None);
}

#[test]
fn a_drag_that_goes_nowhere_keeps_the_column_being_aimed_at() {
    let mut editor = editor_holding("alpha beta");
    editor.begin_selection(2);
    walk_to(&mut editor, 6, 6, true);

    assert!(!editor.extend_selection(6));
    assert_eq!(editor.vertical().preferred_column(), Some(PreferredColumn::new(6)));
}

#[test]
fn selecting_everything_gives_up_the_column_being_aimed_at() {
    let mut editor = editor_holding("alpha beta");
    walk_to(&mut editor, 0, 3, false);

    assert!(editor.select_all());
    let selection = editor.composer().selection().expect("selecting");
    assert_eq!((selection.start(), selection.end()), (0, "alpha beta".len()));
    assert_eq!(editor.vertical().preferred_column(), None);
}
