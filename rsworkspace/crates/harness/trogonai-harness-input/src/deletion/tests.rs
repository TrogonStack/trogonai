use trogonai_harness_host::trace::ScopeFilter;
use trogonai_harness_types::{ImageId, ImageToken, chat::ImageAttachment};

use super::*;
use crate::picker::{ModelPickerStage, ProviderPickerStage};
use crate::scalar::Owner;
use crate::vertical::PreferredColumn;

fn tracer() -> Tracer {
    Tracer::disabled().with_scopes(ScopeFilter::configured(None))
}

fn editor_holding(text: &str) -> Editor {
    let mut editor = Editor::new();
    editor.composer_mut().set_text(text);
    editor
}

#[test]
fn a_backspace_takes_a_letter_and_its_accent_together() {
    let mut editor = editor_holding("Ae\u{301}B");
    editor.composer_mut().set_cursor(1);

    assert!(editor.delete(&tracer(), None, DeletionKind::CharacterRight, PickerPolicy::Clear));
    assert_eq!(editor.composer().text(), "AB");
    assert_eq!(editor.composer().cursor(), 1);
}

#[test]
fn deleting_a_word_takes_the_separators_it_sits_after_with_it() {
    let mut editor = editor_holding("foo-bar  ");

    assert!(editor.delete(&tracer(), None, DeletionKind::WordLeft, PickerPolicy::Clear));
    assert_eq!(editor.composer().text(), "foo-");
    assert_eq!(editor.history().next_undo().map(|edit| edit.removed()), Some("bar  "));
}

#[test]
fn a_delete_key_with_something_selected_takes_the_selection() {
    let mut editor = editor_holding("alpha beta");
    editor
        .pickers_mut()
        .begin_model_picker_flow("rust/provider-model", 0, false, ModelPickerStage::Effort);
    editor
        .pickers_mut()
        .begin_provider_picker_flow("vercel", "account", ProviderPickerStage::Team);
    editor
        .pickers_mut()
        .provider_highlight_mut(ProviderPickerStage::Team)
        .expect("the team stage has a list")
        .select(4);
    editor.begin_selection(2);
    assert!(editor.vertical.apply_target_with_selection(
        &mut editor.composer,
        &editor.entities,
        Some(7),
        PreferredColumn::new(4),
        true,
    ));
    assert!(editor.rejection_mut().begin(Owner::Composer));

    assert!(editor.delete(&tracer(), None, DeletionKind::WordRight, PickerPolicy::Preserve));
    assert_eq!(editor.composer().text(), "aleta");
    assert_eq!(editor.composer().selection(), None);
    assert_eq!(editor.vertical().preferred_column(), None);
    assert_eq!(editor.rejection().owner(), None);
    assert_eq!(editor.pickers().stage(), ModelPickerStage::Effort);
    assert_eq!(
        editor.pickers().provider_highlight(ProviderPickerStage::Team),
        Some(Default::default())
    );
}

#[test]
fn a_press_with_nothing_to_take_leaves_the_picker_flow_open() {
    let mut editor = editor_holding("aleta");
    editor
        .pickers_mut()
        .begin_model_picker_flow("rust/provider-model", 0, false, ModelPickerStage::Effort);
    editor.composer_mut().set_cursor(0);

    assert!(!editor.delete(&tracer(), None, DeletionKind::CharacterLeft, PickerPolicy::Clear));
    assert_eq!(editor.pickers().stage(), ModelPickerStage::Effort);

    assert!(editor.delete(&tracer(), None, DeletionKind::CharacterRight, PickerPolicy::Clear));
    assert_eq!(editor.pickers().stage(), ModelPickerStage::Model);
}

#[test]
fn deleting_into_an_image_placeholder_takes_all_of_it_and_the_image() {
    let placeholder = "[Image #7]";
    let mut editor = editor_holding(&format!("{placeholder} tail"));
    editor.composer_mut().set_cursor(0);
    editor.entities_mut().register_image_token(ImageToken {
        span: Span::new(0, placeholder.len()).expect("ends in order"),
        id: ImageId::new(7),
    });
    let mut images = vec![ImageAttachment {
        id: 7,
        path: "/tmp/7.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }];

    assert!(editor.delete(
        &tracer(),
        Some(&mut images),
        DeletionKind::CharacterRight,
        PickerPolicy::Clear
    ));
    assert_eq!(editor.composer().text(), " tail");
    assert!(editor.entities().images().is_empty());
    assert!(images.is_empty());
    assert!(editor.history().next_undo().is_none());
}
