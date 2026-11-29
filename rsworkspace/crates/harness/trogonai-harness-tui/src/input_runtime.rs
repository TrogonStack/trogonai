//! Terminal-owned input routing and composer layout integration.
//!
//! The editor state remains in [`trogonai_harness_input`]; this module owns only the terminal parsers and attaches each focused product surface's interpretation to decoded input.

use trogonai_harness_agent::question_prompt::{
    Action as QuestionAction, ChoiceDirection, FreeformEdit, TypedCharacter,
};
use trogonai_harness_agent::terminal_input::{
    DecodedTerminalAction, RawTerminalInput, TerminalInputEvent, TerminalInputIngress,
};
use trogonai_harness_input::{Action, Editor, MoveKind, ShortcutAction, TerminalDecodeContext};
use trogonai_harness_permissions::{Action as ApprovalAction, DraftEdit};
use trogonai_harness_text::{CursorMove, Deletion};
use trogonai_harness_types::{ImageAttachment, UnixMillis};

use crate::cursor_probe;
use crate::native_clear_probe;
use crate::terminal_action_decoder::TerminalActionDecoder;
use crate::theme_monitor;
use crate::visual_layout::{self, Direction, Source, VerticalScan};

/// Which terminal parser supplied a byte held back for later routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeferredTerminalInputSource {
    /// The terminal theme monitor.
    ThemeMonitor,
    /// The terminal cursor-position probe.
    CursorProbe,
}

/// The subsystem that currently owns bytes read from the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminalInputOwner {
    /// The terminal theme monitor.
    ThemeMonitor,
    /// An active bracketed paste.
    Paste,
    /// Trogonai's ordinary input router.
    TrogonaiInput,
}

/// Selects the highest-priority active terminal-input consumer.
#[must_use]
pub fn terminal_input_owner(monitor: &theme_monitor::Monitor, paste_active: bool) -> TerminalInputOwner {
    if monitor.owns_input() {
        TerminalInputOwner::ThemeMonitor
    } else if paste_active {
        TerminalInputOwner::Paste
    } else if monitor.is_enabled() {
        TerminalInputOwner::ThemeMonitor
    } else {
        TerminalInputOwner::TrogonaiInput
    }
}

/// Maps one raw byte to an approval-prompt action.
#[must_use]
pub const fn approval_action_from_byte(byte: u8) -> Option<ApprovalAction> {
    match byte {
        3 => Some(ApprovalAction::Deny),
        b'\r' | b'\n' => Some(ApprovalAction::Submit),
        b'\t' => Some(ApprovalAction::Tab),
        0x7f | 0x08 => Some(ApprovalAction::Backspace),
        b'1'..=b'3' => Some(ApprovalAction::Number(byte - b'1')),
        0x20..=0x7e => Some(ApprovalAction::InsertAscii(byte)),
        _ => None,
    }
}

fn cursor_move_from_kind(kind: MoveKind) -> Option<CursorMove> {
    match kind {
        MoveKind::CharacterLeft => Some(CursorMove::Left),
        MoveKind::CharacterRight => Some(CursorMove::Right),
        MoveKind::LineStart | MoveKind::DraftStart => Some(CursorMove::Start),
        MoveKind::LineEnd | MoveKind::DraftEnd => Some(CursorMove::End),
        MoveKind::WordLeft => Some(CursorMove::WordLeft),
        MoveKind::WordRight => Some(CursorMove::WordRight),
        MoveKind::ParagraphUp
        | MoveKind::ParagraphDown
        | MoveKind::VisualUp
        | MoveKind::VisualDown
        | MoveKind::PageUp
        | MoveKind::PageDown => None,
    }
}

fn deletion_from_shortcut(shortcut: ShortcutAction) -> Option<Deletion> {
    match shortcut {
        ShortcutAction::DeleteForward => Some(Deletion::Forward),
        ShortcutAction::DeleteWordLeft => Some(Deletion::WordLeft),
        ShortcutAction::DeleteWhitespaceWordLeft => Some(Deletion::TokenLeft),
        ShortcutAction::DeleteWordRight => Some(Deletion::WordRight),
        ShortcutAction::DeleteToLineStart => Some(Deletion::ToLineStart),
        ShortcutAction::DeleteToLineEnd => Some(Deletion::ToLineEnd),
        ShortcutAction::Move(_)
        | ShortcutAction::SelectAll
        | ShortcutAction::CopySelection
        | ShortcutAction::CutSelection
        | ShortcutAction::Undo
        | ShortcutAction::Redo
        | ShortcutAction::HistoryNext
        | ShortcutAction::DeleteBackward
        | ShortcutAction::Yank
        | ShortcutAction::Redraw
        | ShortcutAction::InsertNewline => None,
    }
}

fn approval_draft_action_from_shortcut(shortcut: ShortcutAction) -> Option<DraftEdit> {
    match shortcut {
        ShortcutAction::Move(intent) => cursor_move_from_kind(intent.kind()).map(DraftEdit::Move),
        _ => deletion_from_shortcut(shortcut).map(DraftEdit::Delete),
    }
}

fn approval_action_from_raw_byte(byte: u8) -> Option<ApprovalAction> {
    crate::shortcuts::from_focused_editor_control_byte(byte)
        .and_then(approval_draft_action_from_shortcut)
        .map(ApprovalAction::EditDraft)
        .or_else(|| approval_action_from_byte(byte))
}

fn question_action_from_byte(byte: u8, freeform_selected: bool) -> Option<QuestionAction> {
    match byte {
        3 => Some(QuestionAction::Cancel),
        b'\r' | b'\n' => Some(QuestionAction::Submit),
        b'\t' => Some(QuestionAction::NextEntry),
        0x7f | 0x08 if freeform_selected => {
            Some(QuestionAction::EditFreeform(FreeformEdit::Delete(Deletion::Backward)))
        }
        b'1'..=b'9' if !freeform_selected => Some(QuestionAction::SelectOrdinal(usize::from(byte - b'1'))),
        0x20..=0x7e if freeform_selected => TypedCharacter::new(char::from(byte)).map(QuestionAction::Insert),
        _ => None,
    }
}

fn question_freeform_action_from_shortcut(shortcut: ShortcutAction) -> Option<FreeformEdit> {
    match shortcut {
        ShortcutAction::Move(intent) => cursor_move_from_kind(intent.kind()).map(FreeformEdit::Move),
        _ => deletion_from_shortcut(shortcut).map(FreeformEdit::Delete),
    }
}

fn question_action_from_shortcut(shortcut: ShortcutAction, freeform_selected: bool) -> Option<QuestionAction> {
    if let ShortcutAction::Move(intent) = shortcut
        && intent.extends_selection()
    {
        match intent.kind() {
            MoveKind::VisualUp => {
                return Some(QuestionAction::MoveChoice(ChoiceDirection::Previous));
            }
            MoveKind::VisualDown => {
                return Some(QuestionAction::MoveChoice(ChoiceDirection::Next));
            }
            MoveKind::CharacterLeft
            | MoveKind::CharacterRight
            | MoveKind::WordLeft
            | MoveKind::WordRight
            | MoveKind::LineStart
            | MoveKind::LineEnd
            | MoveKind::DraftStart
            | MoveKind::DraftEnd
            | MoveKind::ParagraphUp
            | MoveKind::ParagraphDown
            | MoveKind::PageUp
            | MoveKind::PageDown => {}
        }
    }
    freeform_selected
        .then(|| question_freeform_action_from_shortcut(shortcut))
        .flatten()
        .map(QuestionAction::EditFreeform)
}

fn question_action_from_raw_byte(byte: u8, freeform_selected: bool) -> Option<QuestionAction> {
    if freeform_selected
        && let Some(shortcut) = crate::shortcuts::from_focused_editor_control_byte(byte)
        && let Some(action) = question_action_from_shortcut(shortcut, true)
    {
        return Some(action);
    }
    question_action_from_byte(byte, freeform_selected)
}

fn question_action_from_decoded(
    action: Action,
    shortcut: Option<ShortcutAction>,
    freeform_selected: bool,
) -> Option<QuestionAction> {
    if let Action::RemappedByte(byte) = action {
        return question_action_from_raw_byte(byte, freeform_selected);
    }
    shortcut.and_then(|shortcut| question_action_from_shortcut(shortcut, freeform_selected))
}

fn map_ingress(ingress: TerminalInputIngress, freeform_selected: bool) -> TerminalInputIngress {
    let event = ingress.event().map(|event| match event {
        TerminalInputEvent::Raw(mut raw) => {
            decorate_raw(&mut raw, freeform_selected);
            TerminalInputEvent::Raw(raw)
        }
        TerminalInputEvent::Action(mut decoded) => {
            decorate_decoded(&mut decoded, freeform_selected);
            TerminalInputEvent::Action(decoded)
        }
        TerminalInputEvent::PasteByte(byte) => TerminalInputEvent::PasteByte(byte),
    });

    let mut mapped = TerminalInputIngress::default();
    if ingress.interrupts_pending_text() {
        mapped.interrupt_pending_text();
    }
    if let Some(byte) = ingress.replay_byte_after_routing() {
        mapped.replay_after_routing(byte);
    }
    if let Some(event) = event {
        mapped.set_event(event);
    }
    mapped
}

fn decorate_raw(raw: &mut RawTerminalInput, freeform_selected: bool) {
    raw.approval_action = approval_action_from_raw_byte(raw.byte);
    raw.question_action = question_action_from_raw_byte(raw.byte, freeform_selected);
}

fn decorate_decoded(decoded: &mut DecodedTerminalAction, freeform_selected: bool) {
    decoded.approval_focused_edit = decoded.composer_shortcut.and_then(approval_draft_action_from_shortcut);
    decoded.question_action =
        question_action_from_decoded(decoded.action, decoded.composer_shortcut, freeform_selected);
}

/// State shared by terminal probes and terminal action decoding.
#[derive(Debug, Default)]
pub struct InputRuntime {
    /// Cursor-position reply parser.
    pub terminal_cursor_probe: cursor_probe::Parser,
    /// Theme-change reply monitor.
    pub terminal_theme_monitor: theme_monitor::Monitor,
    /// Native clear probe state.
    pub native_clear_probe: native_clear_probe::Runtime,
    terminal_action_decoder: TerminalActionDecoder,
    deferred_terminal_input_source: Option<DeferredTerminalInputSource>,
}

impl InputRuntime {
    /// Discards an incomplete terminal action.
    pub fn reset_escape_decoder(&mut self) {
        self.terminal_action_decoder.reset();
    }

    /// Whether the action decoder is waiting for more terminal bytes.
    #[must_use]
    pub fn has_pending_terminal_action(&self) -> bool {
        self.terminal_action_decoder.has_pending()
    }

    /// Whether any terminal parser is holding unfinished input.
    #[must_use]
    pub fn has_pending_terminal_input(&self) -> bool {
        self.has_pending_terminal_action()
            || self.terminal_theme_monitor.has_pending_input()
            || self.terminal_cursor_probe.has_pending_input()
    }

    /// Decodes one terminal byte and attaches focused-surface interpretations.
    pub fn decode_terminal_byte(&mut self, byte: u8, context: TerminalDecodeContext) -> TerminalInputIngress {
        if context.paste_active {
            return crate::terminal_action_decoder::paste_byte_ingress(byte);
        }
        map_ingress(
            self.terminal_action_decoder.feed(byte, context),
            context.question_freeform_selected,
        )
    }

    /// Resolves an incomplete terminal action once its quiet timeout expires.
    pub fn flush_terminal_action(
        &mut self,
        now: UnixMillis,
        timeout_ms: i64,
        paste_active: bool,
    ) -> TerminalInputIngress {
        self.terminal_action_decoder.flush(now, timeout_ms, paste_active)
    }

    /// Takes the next held-back byte, preferring the theme monitor.
    pub fn take_deferred_terminal_input_byte(&mut self) -> Option<u8> {
        if let Some(byte) = self.take_deferred_theme_monitor_byte() {
            return Some(byte);
        }
        let byte = self.terminal_cursor_probe.take_deferred_byte()?;
        self.deferred_terminal_input_source = Some(DeferredTerminalInputSource::CursorProbe);
        Some(byte)
    }

    /// Takes the next byte held back by the theme monitor.
    pub fn take_deferred_theme_monitor_byte(&mut self) -> Option<u8> {
        debug_assert!(self.deferred_terminal_input_source.is_none());
        let byte = self.terminal_theme_monitor.take_deferred_byte()?;
        self.deferred_terminal_input_source = Some(DeferredTerminalInputSource::ThemeMonitor);
        Some(byte)
    }

    /// Marks the last held-back byte as dispatched and returns its source.
    pub fn consume_deferred_terminal_input_dispatch(&mut self) -> Option<DeferredTerminalInputSource> {
        let source = self.deferred_terminal_input_source.take()?;
        match source {
            DeferredTerminalInputSource::ThemeMonitor => {
                let consumed = self.terminal_theme_monitor.consume_deferred_input_dispatch();
                debug_assert!(consumed, "theme monitor must have a deferred dispatch in flight");
            }
            DeferredTerminalInputSource::CursorProbe => {
                let consumed = self.terminal_cursor_probe.consume_deferred_input_dispatch();
                debug_assert!(consumed, "cursor probe must have a deferred dispatch in flight");
            }
        }
        Some(source)
    }
}

fn layout_source<'a>(input: &'a Editor, terminal_cols: u16, pending_images: &'a [ImageAttachment]) -> Source<'a> {
    let entities = input.entities();
    let mut source = Source::new(
        input.composer().text().as_bytes(),
        input.composer().cursor(),
        terminal_cols,
    );
    source.images = pending_images;
    source.pasted_blocks = entities.pastes().blocks();
    source.image_tokens = entities.images();
    source.skill_tokens = entities.skills();
    source
}

/// Finds the composer cursor target on the adjacent visual row.
#[must_use]
pub fn scan_input_cursor_vertical(
    input: &Editor,
    direction: Direction,
    terminal_cols: u16,
    pending_images: &[ImageAttachment],
) -> VerticalScan {
    visual_layout::scan_adjacent_row(
        layout_source(input, terminal_cols, pending_images),
        direction,
        input.vertical().preferred_column().map(|column| column.cells()),
    )
}

/// Finds the composer cursor target `row_count` visual rows away.
#[must_use]
pub fn scan_input_cursor_rows(
    input: &Editor,
    direction: Direction,
    row_count: usize,
    terminal_cols: u16,
    pending_images: &[ImageAttachment],
) -> VerticalScan {
    visual_layout::scan_row_delta(
        layout_source(input, terminal_cols, pending_images),
        direction,
        row_count,
        input.vertical().preferred_column().map(|column| column.cells()),
    )
}

#[cfg(test)]
#[path = "input_runtime_tests.rs"]
mod tests;
