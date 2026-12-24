use trogonai_harness_host::trace::ScopeFilter;
use trogonai_harness_text::Composer;

use trogonai_harness_types::ImageToken;

use super::*;
use crate::entities::SkillToken;
use crate::paste::{PasteId, PastedBlock};
use crate::picker::ModelPickerStage;
use crate::scalar::Owner;
use crate::vertical::PreferredColumn;

fn tracer() -> Tracer {
    Tracer::disabled().with_scopes(ScopeFilter::configured(None))
}

fn span(start: usize, end: usize) -> Span {
    Span::new(start, end).expect("the test wrote the ends in order")
}

fn editor_holding(text: &str) -> Editor {
    let mut editor = Editor::new();
    editor.composer_mut().set_text(text);
    editor
}

fn select(composer: &mut Composer, start: usize, end: usize) {
    composer.begin_selection(start);
    composer.extend_selection(end);
}

#[test]
fn a_range_the_text_does_not_admit_has_no_cursor_to_end_at() {
    assert!(Span::new(5, 2).is_none());
    assert_eq!(planned_cursor("abcdef", span(2, 7), 1, 0), None);
    assert_eq!(planned_cursor("é", span(0, 1), 1, 0), None);
}

#[test]
fn a_cursor_aimed_past_the_end_lands_on_the_end() {
    assert_eq!(planned_cursor("abcdef", span(2, 5), 4, 99), Some(7));
}

#[test]
fn writing_over_a_selection_takes_the_selection_with_it() {
    let mut editor = editor_holding("abcdef");
    select(editor.composer_mut(), 2, 5);

    assert_eq!(
        editor.replace_selection_within(&tracer(), None, "WXYZ", 7),
        WriteOutcome::Written
    );
    assert_eq!(editor.composer().text(), "abWXYZf");
    assert_eq!(editor.composer().cursor(), 6);
    assert_eq!(editor.composer().selection(), None);
}

#[test]
fn a_replacement_that_would_not_fit_leaves_every_piece_of_state_alone() {
    let mut editor = editor_holding("abWXYZf");
    editor
        .pickers_mut()
        .begin_model_picker_flow("rust/provider-model", 2, false, ModelPickerStage::Effort);
    editor.pickers_mut().file_highlight_mut().select(3);
    editor.pickers_mut().file_highlight_mut().scroll_to(1);
    editor
        .vertical
        .apply_target(&mut editor.composer, &editor.entities, Some(2), PreferredColumn::new(7));
    select(editor.composer_mut(), 2, 6);
    assert!(editor.rejection_mut().begin(Owner::Composer));

    assert_eq!(
        editor.replace_selection_within(&tracer(), None, "123456789", 7),
        WriteOutcome::OverLimit
    );
    assert_eq!(editor.composer().text(), "abWXYZf");
    let selection = editor.composer().selection().expect("still selecting");
    assert_eq!((selection.start(), selection.end()), (2, 6));
    assert_eq!(editor.pickers().stage(), ModelPickerStage::Effort);
    assert_eq!(editor.pickers().file_highlight().row(), 3);
    assert_eq!(editor.pickers().file_highlight().window_start(), 1);
    assert_eq!(editor.vertical().preferred_column(), Some(PreferredColumn::new(7)));
    assert_eq!(editor.rejection().owner(), Some(Owner::Composer));
}

#[test]
fn a_range_running_past_the_end_changes_nothing_and_says_so() {
    let mut editor = editor_holding("abc");
    assert!(editor.rejection_mut().begin(Owner::Composer));

    assert_eq!(
        editor.replace_range_within(&tracer(), None, span(1, 4), "x", 2, 8),
        WriteOutcome::NothingToReplace
    );
    assert_eq!(editor.composer().text(), "abc");
    assert_eq!(editor.composer().cursor(), 3);
    assert_eq!(editor.rejection().owner(), Some(Owner::Composer));
}

#[test]
fn deleting_a_skill_token_lets_go_of_the_skill_it_named() {
    let mut editor = editor_holding("$review ");
    editor.entities_mut().register_skill_token(SkillToken::new(
        span(0, "$review".len()),
        "review",
        "/skills/review.md",
        None,
    ));
    select(editor.composer_mut(), 0, "$review".len());

    assert!(editor.delete_selection(&tracer(), None));
    assert_eq!(editor.composer().text(), " ");
    assert!(editor.entities().skills().is_empty());
    assert_eq!(editor.composer().selection(), None);
}

#[test]
fn writing_over_a_placeholder_lets_go_of_what_it_stood_for() {
    let placeholder = "[Pasted text #1, 1 line]";
    let mut editor = editor_holding(placeholder);
    editor.entities_mut().register_pasted_block(PastedBlock::new(
        PasteId::new(1),
        "expanded",
        span(0, placeholder.len()),
    ));

    assert_eq!(
        editor.replace_range_within(&tracer(), None, span(0, placeholder.len()), "ok", 2, 2,),
        WriteOutcome::Written
    );
    assert_eq!(editor.composer().text(), "ok");
    assert!(editor.entities().pastes().is_empty());
}

#[test]
fn the_ceiling_counts_a_placeholder_left_outside_the_replaced_range() {
    let placeholder = "[Pasted text #1, 1 line]";
    let backing = "expanded backing that exceeds the placeholder width";
    let mut text = String::from(placeholder);
    text.push('x');
    let mut editor = editor_holding(&text);
    editor
        .entities_mut()
        .register_pasted_block(PastedBlock::new(PasteId::new(1), backing, span(0, placeholder.len())));
    assert!(editor.rejection_mut().begin(Owner::Composer));

    let ceiling = placeholder.len() + "ok".len();
    assert_eq!(
        editor.replace_range_within(
            &tracer(),
            None,
            span(placeholder.len(), placeholder.len() + 1),
            "ok",
            ceiling,
            ceiling,
        ),
        WriteOutcome::OverLimit
    );
    assert_eq!(editor.composer().text(), text);
    assert_eq!(editor.composer().cursor(), placeholder.len() + 1);
    assert_eq!(editor.entities().pastes().len(), 1);
    assert_eq!(editor.rejection().owner(), Some(Owner::Composer));
}

#[test]
fn writing_over_an_image_placeholder_takes_the_image_with_it() {
    let placeholder = "[Image #7]";
    let mut editor = editor_holding(placeholder);
    editor.entities_mut().register_image_token(ImageToken {
        span: span(0, placeholder.len()),
        id: ImageId::new(7),
    });
    let mut images = vec![ImageAttachment {
        id: 7,
        path: "/tmp/7.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }];

    assert_eq!(
        editor.replace_range_within(&tracer(), Some(&mut images), span(0, placeholder.len()), "done", 4, 4,),
        WriteOutcome::Written
    );
    assert_eq!(editor.composer().text(), "done");
    assert!(editor.entities().images().is_empty());
    assert!(images.is_empty());
}
