use std::sync::Arc;
use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter};
use trogonai_harness_images::NoSnapshots;
use trogonai_harness_types::{Span, UnixMillis};

use super::*;
use crate::framing::Destination;
use crate::history::{CursorSpan, Edit};
use crate::kill_ring::LineBounds;
use crate::paste::{PasteId, PastedBlock};
use crate::picker::{InlinePickerKind, ModelPickerStage, ProviderPickerStage};
use crate::prompt_history::{Direction, Recall, Recalling};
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

fn ring_holding(text: &str) -> KillRing {
    let mut editor = Editor::new();
    editor.composer.set_text(text);
    let mut ring = KillRing::new();
    assert!(
        ring.delete_range(
            &tracer(),
            &mut editor,
            None,
            LineBounds::of(text, 0),
            span(0, text.len()),
        )
        .expect("a cut of plain text")
    );
    ring
}

#[test]
fn a_session_reset_clears_what_is_being_typed_and_keeps_the_prompts_already_sent() {
    let mut prompts = PromptHistory::new();
    prompts.install_text_entries(&["one", "two"]);

    let mut editor = Editor::new();
    editor.composer.set_text("draft");
    assert_eq!(
        prompts
            .navigate(
                &tracer(),
                Direction::Older,
                &mut editor,
                Recalling {
                    images: None,
                    copier: &NoSnapshots,
                    first_image_id: 1,
                    max_len: 4096,
                }
            )
            .expect("a text-only recall"),
        Recall::Moved(0)
    );

    editor.pickers.dismiss_inline_picker(InlinePickerKind::Slash);
    editor.pickers.model_highlight_mut().select(3);
    editor.pickers.model_highlight_mut().scroll_to(2);
    editor.pickers.file_highlight_mut().select(4);
    editor.pickers.file_highlight_mut().scroll_to(1);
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
        .scroll_to(3);
    let end = editor.composer.len();
    assert!(editor.vertical.apply_target(
        &mut editor.composer,
        &editor.entities,
        Some(end),
        PreferredColumn::new(4),
    ));
    assert!(editor.composer.begin_selection(0));
    assert!(editor.composer.extend_selection(end));
    editor
        .entities
        .register_pasted_block(PastedBlock::new(PasteId::new(7), "pasted backing", Span::empty()));
    editor
        .history
        .record(Edit::new(0, "", "draft", CursorSpan::new(0, "draft".len())));
    editor.entities.set_next_paste_id(PasteId::new(8));
    assert!(editor.rejection.begin(Owner::Composer));

    let mut kill_ring = ring_holding("killed draft");
    let mut paste = BracketedPaste::new();
    paste.begin(&tracer(), Destination::Field(Owner::Composer), usize::MAX);
    for byte in b"pending paste" {
        paste.consume_byte(*byte);
    }
    let mut scalar = ScalarStream::new();
    scalar.advance(Owner::Composer, 0xE2);
    let mut gestures = Gestures::new();
    gestures.press_ctrl_c_exit(UnixMillis::new(123));
    gestures.press_escape_clear(UnixMillis::new(456));
    gestures.press_escape_interrupt(UnixMillis::new(789));

    assert!(editor.composer.selection().is_some());
    assert_eq!(editor.vertical.preferred_column(), Some(PreferredColumn::new(4)));

    Resetting {
        editor: &mut editor,
        prompts: &mut prompts,
        kill_ring: &mut kill_ring,
        paste: &mut paste,
        scalar: &mut scalar,
        gestures: &mut gestures,
    }
    .reset_for_session(&tracer());

    assert_eq!(editor.composer.text(), "");
    assert!(editor.composer.selection().is_none());
    assert!(editor.entities.pastes().is_empty());
    assert!(kill_ring.is_empty());
    assert!(editor.history.next_undo().is_none());
    assert_eq!(editor.entities.next_paste_id(), PasteId::new(1));
    assert!(paste.destination().is_none());
    assert!(!scalar.has_pending());
    assert!(!gestures.is_ctrl_c_exit_armed());
    assert!(!gestures.is_escape_clear_armed());
    assert!(!gestures.is_escape_interrupt_armed());
    assert!(editor.rejection.owner().is_none());
    assert!(editor.vertical.preferred_column().is_none());
    assert_eq!(prompts.len(), 2);
    assert!(prompts.active_index().is_none());
    assert_eq!(prompts.entry_text(0), Some("one"));
    assert_eq!(prompts.entry_text(1), Some("two"));
    assert!(!editor.pickers.is_inline_picker_dismissed(InlinePickerKind::Slash));
    assert_eq!(editor.pickers.model_highlight().row(), 0);
    assert_eq!(editor.pickers.model_highlight().window_start(), 0);
    assert_eq!(editor.pickers.file_highlight().row(), 0);
    assert_eq!(editor.pickers.file_highlight().window_start(), 0);
    assert!(!editor.pickers.has_pending_model_picker_selection());
    assert!(!editor.pickers.has_pending_provider_picker_selection());
    assert_eq!(editor.pickers.provider_stage(), ProviderPickerStage::Provider);
    assert_eq!(
        editor.pickers.provider_highlight(ProviderPickerStage::Team),
        Some(Default::default())
    );
}

#[test]
fn clearing_what_is_being_typed_leaves_the_cut_text_and_the_arriving_paste_alone() {
    let mut editor = Editor::new();
    editor.composer.set_text("draft");
    let mut prompts = PromptHistory::new();
    prompts.install_text_entries(&["one"]);
    let mut kill_ring = ring_holding("killed draft");
    let mut paste = BracketedPaste::new();
    paste.begin(&tracer(), Destination::Field(Owner::Composer), usize::MAX);
    for byte in b"arriving" {
        paste.consume_byte(*byte);
    }
    let mut scalar = ScalarStream::new();
    let mut gestures = Gestures::new();
    gestures.press_ctrl_c_exit(UnixMillis::new(7));
    gestures.press_escape_interrupt(UnixMillis::new(8));
    editor.entities.set_next_paste_id(PasteId::new(4));
    editor
        .pickers
        .begin_provider_picker_flow("vercel", "account", ProviderPickerStage::Team);

    Resetting {
        editor: &mut editor,
        prompts: &mut prompts,
        kill_ring: &mut kill_ring,
        paste: &mut paste,
        scalar: &mut scalar,
        gestures: &mut gestures,
    }
    .clear_current(&tracer());

    assert_eq!(editor.composer.text(), "");
    assert_eq!(kill_ring.text(), "killed draft");
    assert_eq!(paste.destination(), Some(Destination::Field(Owner::Composer)));
    assert!(gestures.is_ctrl_c_exit_armed());
    assert!(gestures.is_escape_interrupt_armed());
    assert_eq!(editor.entities.next_paste_id(), PasteId::new(4));
    assert_eq!(prompts.len(), 1);
    assert!(!editor.pickers.has_pending_provider_picker_selection());
    assert_eq!(editor.pickers.provider_stage(), ProviderPickerStage::Provider);
}

#[test]
fn a_reset_says_which_half_read_character_and_how_much_selection_it_let_go_of() {
    let (tracer, sink) = traced();
    let mut editor = Editor::new();
    editor.composer.set_text("selected");
    assert!(editor.composer.select_all());
    let mut prompts = PromptHistory::new();
    let mut kill_ring = KillRing::new();
    let mut paste = BracketedPaste::new();
    let mut scalar = ScalarStream::new();
    scalar.advance(Owner::QuestionFreeform, 0xE2);
    let mut gestures = Gestures::new();
    gestures.press_escape_clear(UnixMillis::new(9));
    gestures.press_escape_interrupt(UnixMillis::new(11));

    Resetting {
        editor: &mut editor,
        prompts: &mut prompts,
        kill_ring: &mut kill_ring,
        paste: &mut paste,
        scalar: &mut scalar,
        gestures: &mut gestures,
    }
    .reset_for_session(&tracer);

    let written = sink.written();
    assert!(
        written.contains("text scalar dropped owner=question_freeform bytes=1 reason=input_cleared"),
        "{written}"
    );
    assert!(
        written.contains("selection dropped bytes=8 reason=input_cleared"),
        "{written}"
    );
    assert!(
        written.contains("event=esc_clear_disarmed reason=pending_gesture_reset"),
        "{written}"
    );
    assert!(
        written.contains("event=esc_interrupt_disarmed reason=pending_gesture_reset"),
        "{written}"
    );
    assert!(!written.contains("event=ctrl_c_exit_disarmed"), "{written}");
}
