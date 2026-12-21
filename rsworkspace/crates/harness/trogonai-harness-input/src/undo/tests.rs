use trogonai_harness_host::trace::ScopeFilter;
use trogonai_harness_text::Composer;
use trogonai_harness_types::{ImageId, ImageToken};

use super::*;
use crate::history::{CursorSpan, Edit};
use crate::picker::{ModelPickerStage, ProviderPickerStage};
use crate::scalar::Owner;
use crate::vertical::PreferredColumn;

fn tracer() -> Tracer {
    Tracer::disabled().with_scopes(ScopeFilter::configured(None))
}

fn editor(text: &str) -> Editor {
    let mut editor = Editor::new();
    editor.composer_mut().set_text(text);
    editor
}

#[test]
fn walking_an_edit_back_and_forward_again_closes_whatever_was_open() {
    let tracer = tracer();
    let mut editor = editor("ab ");
    editor
        .history_mut()
        .record(Edit::new(1, "", "b", CursorSpan::new(1, 2)));
    editor
        .pickers_mut()
        .begin_model_picker_flow("rust/provider-model", 2, true, ModelPickerStage::Effort);
    editor.pickers_mut().file_highlight_mut().select(3);
    editor.pickers_mut().file_highlight_mut().scroll_to(1);
    editor
        .pickers_mut()
        .begin_provider_picker_flow("vercel", "account", ProviderPickerStage::Team);
    editor
        .pickers_mut()
        .provider_highlight_mut(ProviderPickerStage::Team)
        .expect("the team stage has a list")
        .select(5);
    let (text, cursor) = (editor.composer().text().to_owned(), editor.composer().cursor());
    editor.entities_mut().mark_file_completion_separator(&text, cursor, 2);
    assert!(editor.vertical_mut().apply_target(
        &mut Composer::new(),
        &RegisteredEntities::new(),
        Some(0),
        PreferredColumn::new(1),
    ));
    assert!(editor.rejection_mut().begin(Owner::Composer));

    assert!(editor.undo(&tracer));
    assert_eq!(editor.composer().text(), "a ");
    assert_eq!(editor.composer().cursor(), 1);
    assert!(editor.history().next_undo().is_none());
    assert!(editor.history().next_redo().is_some());
    assert!(editor.entities().pending_auto_separator().is_none());
    assert_eq!(editor.vertical().preferred_column(), None);
    assert!(!editor.pickers().has_pending_model_picker_selection());
    assert_eq!(editor.pickers().file_highlight().row(), 0);
    assert_eq!(editor.pickers().file_highlight().window_start(), 0);
    assert_eq!(
        editor.pickers().provider_highlight(ProviderPickerStage::Team),
        Some(Default::default())
    );
    assert_eq!(editor.rejection().owner(), None);

    assert!(editor.redo(&tracer));
    assert_eq!(editor.composer().text(), "ab ");
    assert_eq!(editor.composer().cursor(), 2);
    assert!(editor.history().next_undo().is_some());
    assert!(editor.history().next_redo().is_none());
}

#[test]
fn an_entry_the_text_no_longer_admits_takes_the_whole_history_with_it() {
    let tracer = tracer();
    let mut editor = editor("changed");
    editor
        .history_mut()
        .record(Edit::new(0, "", "recorded", CursorSpan::new(0, "recorded".len())));

    assert!(!editor.undo(&tracer));
    assert_eq!(editor.composer().text(), "changed");
    assert!(editor.history().next_undo().is_none());
    assert!(editor.history().next_redo().is_none());
}

#[test]
fn an_entry_a_placeholder_now_covers_is_refused_without_touching_the_text() {
    let tracer = tracer();
    let mut editor = editor("tag");
    editor
        .history_mut()
        .record(Edit::new(0, "", "tag", CursorSpan::new(0, 3)));
    editor.entities_mut().register_image_token(ImageToken {
        span: Span::new(0, 3).expect("a forward range"),
        id: ImageId::new(1),
    });

    assert!(!editor.undo(&tracer));
    assert_eq!(editor.composer().text(), "tag");
    assert_eq!(editor.entities().images().len(), 1);
    assert!(editor.history().next_undo().is_none());
    assert!(editor.history().next_redo().is_none());
}

#[test]
fn a_field_with_nothing_recorded_says_so_without_dropping_anything() {
    let tracer = tracer();
    let mut editor = editor("abc");
    editor
        .history_mut()
        .record(Edit::new(0, "", "abc", CursorSpan::new(0, 3)));

    assert!(!editor.redo(&tracer), "nothing has been walked back yet");
    assert!(
        editor.history().next_undo().is_some(),
        "an empty direction is not a broken history"
    );
}

#[test]
fn walking_an_insertion_back_puts_the_cursor_where_it_stood_before() {
    let tracer = tracer();
    let mut editor = editor("hello world");
    editor
        .history_mut()
        .record(Edit::new(5, "", " world", CursorSpan::new(5, 11)));
    editor.composer_mut().set_cursor(11);

    assert!(editor.undo(&tracer));
    assert_eq!(editor.composer().text(), "hello");
    assert_eq!(editor.composer().cursor(), 5);

    assert!(editor.redo(&tracer));
    assert_eq!(editor.composer().text(), "hello world");
    assert_eq!(editor.composer().cursor(), 11);
}

#[test]
fn walking_a_deletion_back_puts_the_text_back_where_it_was_taken_from() {
    let tracer = tracer();
    let mut editor = editor("hello");
    editor
        .history_mut()
        .record(Edit::new(5, " world", "", CursorSpan::new(11, 5)));

    assert!(editor.undo(&tracer));
    assert_eq!(editor.composer().text(), "hello world");
    assert_eq!(editor.composer().cursor(), 11);
}
