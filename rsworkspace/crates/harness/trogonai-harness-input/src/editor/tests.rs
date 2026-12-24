use trogonai_harness_host::trace::ScopeFilter;

use super::*;
use crate::paste::{PasteId, PastedBlock};
use crate::picker::{ModelPickerStage, ProviderPickerStage};
use crate::scalar::Owner;
use crate::vertical::PreferredColumn;

fn tracer() -> Tracer {
    Tracer::disabled().with_scopes(ScopeFilter::configured(None))
}

fn editor(text: &str) -> Editor {
    let mut editor = Editor::new();
    editor.composer.set_text(text);
    editor
}

#[test]
fn a_refused_keystroke_leaves_every_other_piece_of_state_alone() {
    let tracer = tracer();
    let placeholder = "[Pasted text #1, 1 line]";
    let mut editor = editor(placeholder);
    editor
        .pickers
        .begin_model_picker_flow("openai/gpt-5", 2, false, ModelPickerStage::Effort);
    editor.pickers.file_highlight_mut().select(3);
    editor.pickers.file_highlight_mut().scroll_to(1);
    editor.entities.register_pasted_block(PastedBlock::new(
        PasteId::new(1),
        "expanded",
        Span::new(0, placeholder.len()).expect("a forward range"),
    ));
    editor.vertical.apply_target(
        &mut Composer::new(),
        &RegisteredEntities::new(),
        Some(0),
        PreferredColumn::new(7),
    );
    assert!(editor.rejection.begin(Owner::Composer));

    assert!(!editor.insert_within(&tracer, "!", "expanded".len(), PickerPolicy::Clear));
    assert_eq!(editor.composer.text(), placeholder);
    assert_eq!(editor.vertical.preferred_column(), Some(PreferredColumn::new(7)));
    assert_eq!(editor.rejection.owner(), Some(Owner::Composer));
    assert_eq!(editor.pickers.stage(), ModelPickerStage::Effort);
    assert_eq!(editor.pickers.file_highlight().row(), 3);
    assert_eq!(editor.pickers.file_highlight().window_start(), 1);

    assert!(editor.insert_within(&tracer, "!", "expanded!".len(), PickerPolicy::Clear));
    assert_eq!(editor.composer.text(), format!("{placeholder}!"));
    assert_eq!(editor.vertical.preferred_column(), None);
    assert_eq!(editor.rejection.owner(), None);
    assert_eq!(editor.pickers.stage(), ModelPickerStage::Model);
    assert_eq!(editor.pickers.file_highlight().row(), 3);
    assert_eq!(editor.pickers.file_highlight().window_start(), 1);
    assert_eq!(editor.expanded_len(), Some("expanded!".len()));
}

#[test]
fn editing_resets_the_active_model_stage_and_provider_column() {
    let tracer = tracer();
    let mut editor = editor("draft");
    editor
        .pickers
        .begin_model_picker_flow("openai/gpt-5", 2, false, ModelPickerStage::Effort);
    editor
        .pickers
        .begin_provider_picker_flow("vercel", "account", ProviderPickerStage::Team);
    editor.pickers.effort_highlight_mut().scroll_to(3);
    let team = editor
        .pickers
        .provider_highlight_mut(ProviderPickerStage::Team)
        .expect("the team stage has a list");
    team.select(5);
    team.scroll_to(4);

    editor.insert(&tracer, "x", PickerPolicy::Preserve);

    assert_eq!(editor.pickers.effort_highlight(), Default::default());
    assert_eq!(
        editor.pickers.provider_highlight(ProviderPickerStage::Team),
        Some(Default::default())
    );
    assert_eq!(editor.pickers.provider_stage(), ProviderPickerStage::Team);
}

#[test]
fn a_full_field_still_lets_the_space_a_completion_owes_be_typed() {
    let tracer = tracer();
    let mut editor = editor("@AGENTS.md ");
    let text_len = editor.composer.len();
    editor
        .entities
        .mark_file_completion_separator(editor.composer.text(), editor.composer.cursor(), text_len - 1);

    assert!(!editor.insert_character_within(&tracer, 'x', text_len, PickerPolicy::Clear));
    assert!(editor.insert_character_within(&tracer, ' ', text_len, PickerPolicy::Clear));
    assert_eq!(editor.composer.text(), "@AGENTS.md ");
}

#[test]
fn a_keystroke_that_fits_is_remembered_and_the_field_stops_complaining() {
    let tracer = tracer();
    let mut editor = editor("ab");
    editor.composer.set_cursor(2);
    assert!(editor.rejection.begin(Owner::Composer));

    assert!(editor.insert_within(&tracer, "c", 16, PickerPolicy::Preserve));
    assert_eq!(editor.composer.text(), "abc");
    assert_eq!(editor.rejection.owner(), None);
    let remembered = editor.history.next_undo().expect("the keystroke is undoable");
    assert_eq!(remembered.inserted(), "c");
    assert_eq!(remembered.removed(), "");
    assert_eq!(remembered.cursor(), CursorSpan::new(2, 3));
}

#[test]
fn typing_into_a_placeholder_is_a_boundary_nothing_can_be_walked_back_past() {
    let tracer = tracer();
    let placeholder = "[Pasted text #1, 1 line]";
    let mut editor = editor(placeholder);
    editor.entities.register_pasted_block(PastedBlock::new(
        PasteId::new(1),
        "expanded",
        Span::new(0, placeholder.len()).expect("a forward range"),
    ));
    editor.composer.set_cursor(placeholder.len());
    editor.insert(&tracer, "!", PickerPolicy::Preserve);
    assert!(editor.history.next_undo().is_some());

    editor.composer.set_cursor(4);
    editor.insert(&tracer, "x", PickerPolicy::Preserve);
    assert!(
        editor.history.next_undo().is_none(),
        "the paste it broke cannot be put back, so neither can anything before it"
    );
}

#[test]
fn a_write_for_a_caller_keeping_its_own_record_leaves_no_record_of_its_own() {
    let tracer = tracer();
    let mut editor = editor("ab");
    editor.composer.set_cursor(2);
    editor.vertical.apply_target(
        &mut Composer::new(),
        &RegisteredEntities::new(),
        Some(0),
        PreferredColumn::new(4),
    );

    editor.insert_without_recording(&tracer, "cd");
    assert_eq!(editor.composer.text(), "abcd");
    assert!(editor.history.next_undo().is_none());
    assert_eq!(
        editor.vertical.preferred_column(),
        Some(PreferredColumn::new(4)),
        "the caller's own transaction decides when the column is lost"
    );
}

#[test]
fn typing_nothing_does_nothing() {
    let tracer = tracer();
    let mut editor = editor("ab");
    let before = editor.clone();

    editor.insert(&tracer, "", PickerPolicy::Clear);
    editor.insert_without_recording(&tracer, "");
    assert_eq!(editor, before);
}

#[test]
fn the_limit_counts_what_a_placeholder_stands_for_not_the_placeholder() {
    let placeholder = "[Pasted text #1, 1 line]";
    let mut editor = editor(placeholder);
    editor.entities.register_pasted_block(PastedBlock::new(
        PasteId::new(1),
        "expanded",
        Span::new(0, placeholder.len()).expect("a forward range"),
    ));

    let expanded = editor.expanded_len().expect("the placeholder is backed");
    assert_eq!(expanded, "expanded".len());
    assert!(editor.can_insert(1, expanded + 1));
    assert!(
        !editor.can_insert(1, expanded),
        "the message the model would see is already at the ceiling"
    );
}

#[test]
fn a_replacement_is_measured_against_what_the_placeholders_stand_for() {
    let placeholder = "[Pasted text #1, 1 line]";
    let mut editor = editor(placeholder);
    editor.entities.register_pasted_block(PastedBlock::new(
        PasteId::new(1),
        "expanded",
        Span::new(0, placeholder.len()).expect("a forward range"),
    ));

    let whole = Span::new(0, placeholder.len()).expect("a forward range");
    assert!(editor.can_replace_range(whole, 8, 8));
    assert!(!editor.can_replace_range(whole, 9, 8));
}
