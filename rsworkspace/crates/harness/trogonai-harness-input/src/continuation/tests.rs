use trogonai_harness_host::Tracer;
use trogonai_harness_host::trace::ScopeFilter;

use super::*;
use crate::entities::RegisteredEntities;
use crate::picker::{InlinePickerKind, ModelPickerStage, ProviderPickerStage};
use crate::vertical::PreferredColumn;

fn editor(text: &str) -> Editor {
    let mut editor = Editor::new();
    editor.composer_mut().set_text(text);
    editor
}

fn aim_at(editor: &mut Editor, cells: usize) {
    assert!(editor.vertical_mut().apply_target(
        &mut Composer::new(),
        &RegisteredEntities::new(),
        Some(0),
        PreferredColumn::new(cells),
    ));
}

#[test]
fn a_backslash_has_to_be_the_character_right_before_the_cursor() {
    let mut composer = Composer::new();
    assert_eq!(backslash_before_cursor(&composer), None);

    composer.set_text("x");
    composer.set_cursor(0);
    assert_eq!(backslash_before_cursor(&composer), None);
    composer.set_cursor(1);
    assert_eq!(backslash_before_cursor(&composer), None);

    composer.set_text("x\\y");
    composer.set_cursor(2);
    assert_eq!(backslash_before_cursor(&composer), Some(1));
    composer.set_cursor(3);
    assert_eq!(backslash_before_cursor(&composer), None);
}

#[test]
fn the_line_break_is_one_remembered_edit_that_closes_what_was_open() {
    let mut editor = editor("x \\");
    editor.composer_mut().begin_selection(0);
    editor.composer_mut().extend_selection(3);
    editor
        .pickers_mut()
        .begin_model_picker_flow("rust/provider-model", 2, true, ModelPickerStage::Effort);
    editor.pickers_mut().slash_highlight_mut().select(3);
    editor.pickers_mut().file_highlight_mut().select(4);
    editor.pickers_mut().file_highlight_mut().scroll_to(2);
    editor
        .pickers_mut()
        .begin_provider_picker_flow("vercel", "account", ProviderPickerStage::Team);
    editor
        .pickers_mut()
        .provider_highlight_mut(ProviderPickerStage::Team)
        .expect("the team stage has a list")
        .select(5);
    editor.pickers_mut().dismiss_inline_picker(InlinePickerKind::File);
    let text = editor.composer().text().to_owned();
    editor.entities_mut().mark_file_completion_separator(&text, 2, 1);
    aim_at(&mut editor, 5);

    assert!(editor.replace_backslash_before_cursor_with_newline());
    assert_eq!(editor.composer().text(), "x \n");
    assert_eq!(editor.composer().cursor(), 3);
    assert!(editor.composer().selection().is_none());
    assert_eq!(editor.vertical().preferred_column(), None);
    assert!(!editor.pickers().has_pending_model_picker_selection());
    assert_eq!(editor.pickers().slash_highlight().row(), 0);
    assert_eq!(editor.pickers().file_highlight().row(), 0);
    assert_eq!(editor.pickers().file_highlight().window_start(), 0);
    assert_eq!(
        editor.pickers().provider_highlight(ProviderPickerStage::Team),
        Some(Default::default())
    );
    assert_eq!(editor.pickers().provider_stage(), ProviderPickerStage::Team);
    assert!(!editor.pickers().is_inline_picker_dismissed(InlinePickerKind::File));
    assert!(editor.entities().pending_auto_separator().is_none());

    let remembered = editor.history().next_undo().expect("one edit was recorded");
    assert_eq!(remembered.start(), 2);
    assert_eq!(remembered.removed(), "\\");
    assert_eq!(remembered.inserted(), "\n");
    assert_eq!(remembered.cursor(), CursorSpan::new(3, 3));
}

#[test]
fn without_a_backslash_only_the_aimed_at_column_is_given_up() {
    let mut editor = editor("draft ");
    editor.composer_mut().begin_selection(0);
    editor.composer_mut().extend_selection(6);
    editor
        .pickers_mut()
        .begin_model_picker_flow("rust/provider-model", 1, false, ModelPickerStage::Effort);
    editor.pickers_mut().file_highlight_mut().select(3);
    let text = editor.composer().text().to_owned();
    editor.entities_mut().mark_file_completion_separator(&text, 6, 5);
    aim_at(&mut editor, 4);
    editor
        .history_mut()
        .record(Edit::new(0, "", "draft ", CursorSpan::new(0, 6)));

    assert!(!editor.replace_backslash_before_cursor_with_newline());
    assert_eq!(editor.composer().text(), "draft ");
    let selection = editor.composer().selection().expect("the drag is still on");
    assert_eq!((selection.start(), selection.end()), (0, 6));
    assert!(editor.history().next_undo().is_some());
    assert!(editor.pickers().has_pending_model_picker_selection());
    assert_eq!(editor.pickers().file_highlight().row(), 3);
    assert!(editor.entities().pending_auto_separator().is_some());
    assert_eq!(editor.vertical().preferred_column(), None);
}

#[test]
fn a_line_break_can_be_walked_back_to_the_backslash_it_replaced() {
    let tracer = Tracer::disabled().with_scopes(ScopeFilter::configured(None));
    let mut editor = editor("x \\");

    assert!(editor.replace_backslash_before_cursor_with_newline());
    assert_eq!(editor.composer().text(), "x \n");

    assert!(editor.undo(&tracer));
    assert_eq!(editor.composer().text(), "x \\");
    assert_eq!(editor.composer().cursor(), 3);
}
