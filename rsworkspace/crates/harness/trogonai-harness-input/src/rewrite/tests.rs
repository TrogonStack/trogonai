use std::sync::Arc;
use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter};
use trogonai_harness_types::{ImageId, ImageToken, Span};

use super::*;
use crate::entities::SkillToken;
use crate::history::{CursorSpan, Edit};
use crate::paste::{PasteId, PastedBlock};
use crate::picker::{InlinePickerKind, ModelPickerStage, ProviderPickerStage};
use crate::scalar::Owner;
use crate::vertical::PreferredColumn;

fn tracer() -> Tracer {
    Tracer::disabled().with_scopes(ScopeFilter::configured(None))
}

fn traced() -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some("input")))
        .with_sink(sink.clone());
    (tracer, sink)
}

fn span(start: usize, end: usize) -> Span {
    Span::new(start, end).expect("a span whose ends are in order")
}

fn seeded() -> Editor {
    let mut editor = Editor::new();
    editor.composer.set_text("old draft");
    editor
        .history
        .record(Edit::new(0, "", "old draft", CursorSpan::new(0, "old draft".len())));

    editor
        .pickers
        .begin_model_picker_flow("rust/provider-model", 2, true, ModelPickerStage::Effort);
    editor
        .pickers
        .begin_provider_picker_flow("vercel", "account", ProviderPickerStage::Team);
    editor
        .pickers
        .provider_highlight_mut(ProviderPickerStage::Team)
        .expect("the team stage has a list")
        .select(7);
    editor.pickers.slash_highlight_mut().select(4);
    editor.pickers.slash_highlight_mut().scroll_to(2);
    editor.pickers.dismiss_inline_picker(InlinePickerKind::File);
    editor.pickers.model_highlight_mut().select(5);
    editor.pickers.model_highlight_mut().scroll_to(3);
    editor.pickers.file_highlight_mut().select(6);
    editor.pickers.file_highlight_mut().scroll_to(4);

    editor
        .entities
        .register_pasted_block(PastedBlock::new(PasteId::new(7), "pasted backing", Span::empty()));
    editor.entities.register_image_token(ImageToken {
        span: Span::empty(),
        id: ImageId::new(8),
    });
    editor
        .entities
        .register_skill_token(SkillToken::new(span(0, 0), "review", "/tmp/review/SKILL.md", None));

    let end = editor.composer.len();
    assert!(editor.vertical.apply_target(
        &mut editor.composer,
        &editor.entities,
        Some(end),
        PreferredColumn::new(9),
    ));
    assert!(editor.composer.select_all());
    assert!(editor.rejection.begin(Owner::Composer));
    editor
}

#[test]
fn a_whole_new_message_leaves_nothing_written_against_the_old_one() {
    let mut editor = seeded();

    editor.rewrite(&tracer(), "next\nh\u{e9}");

    assert_eq!(editor.composer.text(), "next\nh\u{e9}");
    assert_eq!(editor.composer.cursor(), "next\nh\u{e9}".len());
    assert!(editor.composer.selection().is_none());
    assert!(editor.history.next_undo().is_none());
    assert!(editor.history.next_redo().is_none());
    assert!(!editor.pickers.has_pending_model_picker_selection());
    assert!(!editor.pickers.has_pending_provider_picker_selection());
    assert_eq!(editor.pickers.provider_stage(), ProviderPickerStage::Provider);
    assert_eq!(
        editor.pickers.provider_highlight(ProviderPickerStage::Team),
        Some(Default::default())
    );
    assert_eq!(editor.pickers.slash_highlight().row(), 0);
    assert_eq!(editor.pickers.slash_highlight().window_start(), 0);
    assert!(!editor.pickers.is_inline_picker_dismissed(InlinePickerKind::File));
    assert_eq!(editor.pickers.model_highlight().row(), 0);
    assert_eq!(editor.pickers.model_highlight().window_start(), 0);
    assert_eq!(editor.pickers.file_highlight().row(), 0);
    assert_eq!(editor.pickers.file_highlight().window_start(), 0);
    assert!(editor.entities.pastes().is_empty());
    assert!(editor.entities.images().is_empty());
    assert!(editor.entities.skills().is_empty());
    assert!(editor.vertical.preferred_column().is_none());
    assert!(editor.rejection.owner().is_none());
}

#[test]
fn a_whole_new_message_keeps_the_paste_numbers_already_handed_out() {
    let mut editor = seeded();
    let next = editor.entities.next_paste_id();

    editor.rewrite(&tracer(), "next");

    assert_eq!(editor.entities.next_paste_id(), next);
}

#[test]
fn a_whole_new_message_says_how_much_of_the_old_one_it_threw_away() {
    let (tracer, sink) = traced();
    let mut editor = seeded();

    editor.rewrite(&tracer, "replacement");

    let written = sink.written();
    for expected in [
        "pasted blocks dropped count=1 reason=input_replaced",
        "image tokens dropped count=1 reason=input_replaced",
        "skill tokens dropped count=1 reason=input_replaced",
        "selection dropped bytes=9 reason=input_replaced",
    ] {
        assert!(written.contains(expected), "{expected}\n{written}");
    }
}
