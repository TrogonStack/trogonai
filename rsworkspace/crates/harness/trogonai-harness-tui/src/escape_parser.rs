//! Decoding of terminal escape sequences into input actions.

use crate::constants::{
    ALT_MODIFIER, CONTROL_SEQUENCE_DISCARD_MAX_BYTES, CTRL_MODIFIER, KEYPAD_SUPPORTED_MODIFIERS, KITTY_DOWN_KEY,
    KITTY_UP_KEY, SGR_MOUSE_MAX_BYTES, SHIFT_MODIFIER, SUPER_MODIFIER,
};
use trogonai_harness_input::{
    Action, Modifiers, MousePointer, MousePointerKind, MouseWheel, MoveIntent, MoveKind, ShortcutAction,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Stage {
    #[default]
    Idle,
    Escape,
    Csi,
    Ss3,
    CsiParam {
        value: u16,
        digit_count: u16,
    },
    CsiModifier {
        keycode: u16,
        value: u16,
    },
    CsiThird {
        modifier_param: u16,
        value: u16,
    },
    ControlSequenceDiscard {
        byte_count: u16,
    },
    KittyKeyEventType {
        keycode: u16,
        modifiers: u16,
        event_type: u16,
    },
    SgrButton,
    SgrColumn,
    SgrRow,
    X10Button,
    X10Column,
    X10Row,
    DiscardSgr {
        remaining: u8,
    },
    DiscardX10 {
        remaining: u8,
    },
}

impl Stage {
    const fn is_legacy_x10_payload(self) -> bool {
        matches!(self, Self::X10Button | Self::X10Column | Self::X10Row)
    }

    const fn is_mouse_report_payload(self) -> bool {
        matches!(
            self,
            Self::SgrButton | Self::SgrColumn | Self::SgrRow | Self::X10Button | Self::X10Column | Self::X10Row
        )
    }

    const fn is_mouse_report_discard(self) -> bool {
        matches!(self, Self::DiscardSgr { .. } | Self::DiscardX10 { .. })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct MouseInput {
    button: u16,
    column: u16,
    row: u16,
    sgr_bytes: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MouseReportDiscardResult {
    Pending,
    ReportEnd,
    Bound,
    Restart,
}

/// Incrementally decodes the bytes following a terminal escape byte.
#[derive(Debug, Default)]
pub struct EscapeParser {
    stage: Stage,
    mouse: MouseInput,
    meta_pref: bool,
}

impl EscapeParser {
    /// Starts decoding an escape sequence.
    pub fn begin(&mut self) {
        self.stage = Stage::Escape;
        self.mouse = MouseInput::default();
        self.meta_pref = false;
    }

    /// Returns whether an escape sequence is incomplete.
    #[must_use]
    pub const fn has_pending(&self) -> bool {
        !matches!(self.stage, Stage::Idle)
    }

    /// Discards the incomplete escape sequence.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) const fn is_legacy_x10_payload(&self) -> bool {
        self.stage.is_legacy_x10_payload()
    }

    pub(crate) const fn is_mouse_report_payload(&self) -> bool {
        self.stage.is_mouse_report_payload()
    }

    pub(crate) const fn is_mouse_report_discard(&self) -> bool {
        self.stage.is_mouse_report_discard()
    }

    pub(crate) const fn is_control_sequence_discard(&self) -> bool {
        matches!(self.stage, Stage::ControlSequenceDiscard { .. })
    }

    pub(crate) const fn is_bare_escape(&self) -> bool {
        matches!(self.stage, Stage::Escape) && !self.meta_pref
    }

    /// Whether only the leading escape has arrived, meta prefix or not.
    ///
    /// This is the stage a quiet timeout may resolve to [`Action::Escape`]; any
    /// other pending stage is a control sequence the terminal left unfinished,
    /// which is discarded rather than read as a keypress.
    pub(crate) const fn is_bare_escape_stage(&self) -> bool {
        matches!(self.stage, Stage::Escape)
    }

    pub(crate) fn begin_mouse_report_discard(&mut self) -> bool {
        let remaining = match self.stage {
            Stage::SgrButton | Stage::SgrColumn | Stage::SgrRow => {
                SGR_MOUSE_MAX_BYTES.saturating_sub(self.mouse.sgr_bytes)
            }
            Stage::X10Button => 3,
            Stage::X10Column => 2,
            Stage::X10Row => 1,
            _ => return false,
        };
        if remaining == 0 {
            self.reset();
            return true;
        }
        self.stage = if self.stage.is_legacy_x10_payload() {
            Stage::DiscardX10 { remaining }
        } else {
            Stage::DiscardSgr { remaining }
        };
        true
    }

    pub(crate) fn consume_mouse_report_discard_byte(&mut self, byte: u8) -> MouseReportDiscardResult {
        debug_assert!(self.is_mouse_report_discard());
        if byte == 0x1b {
            self.begin();
            return MouseReportDiscardResult::Restart;
        }
        if matches!(self.stage, Stage::DiscardSgr { .. }) && matches!(byte, b'M' | b'm') {
            self.reset();
            return MouseReportDiscardResult::ReportEnd;
        }
        let remaining = match self.stage {
            Stage::DiscardSgr { remaining } | Stage::DiscardX10 { remaining } => remaining,
            _ => unreachable!("discard byte outside discard stage"),
        };
        debug_assert!(remaining > 0);
        let remaining = remaining - 1;
        if remaining == 0 {
            self.reset();
            return MouseReportDiscardResult::Bound;
        }
        self.stage = match self.stage {
            Stage::DiscardSgr { .. } => Stage::DiscardSgr { remaining },
            Stage::DiscardX10 { .. } => Stage::DiscardX10 { remaining },
            _ => unreachable!("discard byte outside discard stage"),
        };
        MouseReportDiscardResult::Pending
    }

    /// Consumes one byte following an escape and returns its completed action.
    pub fn feed(&mut self, byte: u8) -> Option<Action> {
        if matches!(self.stage, Stage::Idle) {
            return None;
        }
        if byte == 0x1b && !matches!(self.stage, Stage::Escape) && !self.stage.is_legacy_x10_payload() {
            self.begin();
            return None;
        }

        match self.stage {
            Stage::Idle => None,
            Stage::DiscardSgr { .. } | Stage::DiscardX10 { .. } => {
                self.reset();
                None
            }
            Stage::Escape => self.feed_escape(byte),
            Stage::Csi => self.feed_csi(byte),
            Stage::Ss3 => self.feed_ss3(byte),
            Stage::CsiParam { value, digit_count } => self.feed_csi_param(byte, value, digit_count),
            Stage::CsiModifier { keycode, value } => self.feed_csi_modifier(byte, keycode, value),
            Stage::CsiThird { modifier_param, value } => self.feed_csi_third(byte, modifier_param, value),
            Stage::ControlSequenceDiscard { byte_count } => self.feed_control_sequence_discard(byte, byte_count),
            Stage::KittyKeyEventType {
                keycode,
                modifiers,
                event_type,
            } => self.feed_kitty_key_event_type(byte, keycode, modifiers, event_type),
            Stage::SgrButton => self.feed_sgr_button(byte),
            Stage::SgrColumn => self.feed_sgr_column(byte),
            Stage::SgrRow => self.feed_sgr_row(byte),
            Stage::X10Button => {
                self.mouse.button = u16::from(byte);
                self.stage = Stage::X10Column;
                None
            }
            Stage::X10Column => {
                self.mouse.column = u16::from(byte);
                self.stage = Stage::X10Row;
                None
            }
            Stage::X10Row => {
                let button = self.mouse.button;
                self.reset();
                if button < 32 {
                    return Some(Action::Ignore);
                }
                let normalized = button - 32;
                if normalized & 64 == 0 {
                    return Some(Action::Ignore);
                }
                Some(match normalized & 0b11 {
                    0 => Action::MouseWheel(MouseWheel::Up),
                    1 => Action::MouseWheel(MouseWheel::Down),
                    _ => Action::Ignore,
                })
            }
        }
    }

    fn feed_escape(&mut self, byte: u8) -> Option<Action> {
        match byte {
            b'[' => {
                self.stage = Stage::Csi;
                self.mouse = MouseInput::default();
                None
            }
            b'O' => {
                self.stage = Stage::Ss3;
                None
            }
            b'\r' | b'\n' => self.finish(Action::InsertNewline),
            b'o' => self.finish(Action::Ignore),
            b'b' => self.finish(Action::WordLeft),
            b'f' => self.finish(Action::WordRight),
            b'd' => self.finish(Action::ComposerShortcut(ShortcutAction::DeleteWordRight)),
            0x7f | 0x08 => self.finish(Action::DeleteWordLeft),
            0x1b => {
                self.meta_pref = true;
                None
            }
            _ => self.finish(Action::Ignore),
        }
    }

    fn feed_csi(&mut self, byte: u8) -> Option<Action> {
        let action = match byte {
            b'A' | b'B' | b'C' | b'D' => {
                if self.meta_pref {
                    modified_arrow_action(byte, 0, true)
                } else {
                    plain_arrow_action(byte)
                }
            }
            b'H' => Some(Action::Home),
            b'F' => Some(Action::End),
            b'Z' => Some(Action::TogglePermissionMode),
            b'<' => {
                self.mouse = MouseInput::default();
                self.stage = Stage::SgrButton;
                return None;
            }
            b'M' => {
                self.mouse = MouseInput::default();
                self.stage = Stage::X10Button;
                return None;
            }
            b'?' => return self.begin_control_sequence_discard(byte),
            b'0'..=b'9' => {
                self.stage = Stage::CsiParam {
                    value: u16::from(byte - b'0'),
                    digit_count: 1,
                };
                return None;
            }
            _ => return self.begin_control_sequence_discard(byte),
        };
        self.reset();
        action
    }

    /// Swallows a control sequence whose meaning this side does not decode.
    ///
    /// The intermediate range is what keeps the sequence pending; anything else ends it.
    fn begin_control_sequence_discard(&mut self, byte: u8) -> Option<Action> {
        if (0x20..=0x3f).contains(&byte) {
            self.stage = Stage::ControlSequenceDiscard { byte_count: 1 };
            self.mouse = MouseInput::default();
            return None;
        }
        self.finish(Action::Ignore)
    }

    fn feed_control_sequence_discard(&mut self, byte: u8, byte_count: u16) -> Option<Action> {
        if !(0x20..=0x3f).contains(&byte) {
            return self.finish(Action::Ignore);
        }
        let byte_count = byte_count.saturating_add(1);
        if byte_count >= CONTROL_SEQUENCE_DISCARD_MAX_BYTES {
            return self.finish(Action::Ignore);
        }
        self.stage = Stage::ControlSequenceDiscard { byte_count };
        None
    }

    fn feed_kitty_key_event_type(&mut self, byte: u8, keycode: u16, modifiers: u16, event_type: u16) -> Option<Action> {
        if byte.is_ascii_digit() {
            self.stage = Stage::KittyKeyEventType {
                keycode,
                modifiers,
                event_type: append_decimal_saturating(event_type, byte),
            };
            return None;
        }
        if byte == b'u' {
            let meta_pref = self.meta_pref;
            self.reset();
            if matches!(event_type, 1 | 2) {
                return Some(kitty_unicode_key_action(keycode, modifiers, meta_pref));
            }
            return Some(Action::Ignore);
        }
        self.begin_control_sequence_discard(byte)
    }

    fn feed_csi_param(&mut self, byte: u8, value: u16, digit_count: u16) -> Option<Action> {
        if byte.is_ascii_digit() {
            self.stage = Stage::CsiParam {
                value: append_decimal_saturating(value, byte),
                digit_count: digit_count.saturating_add(1),
            };
            return None;
        }
        if byte == b';' {
            self.stage = Stage::CsiModifier {
                keycode: value,
                value: 0,
            };
            return None;
        }

        if byte == b'u' {
            let meta_pref = self.meta_pref;
            self.reset();
            // Single-parameter CSI u: no `;`, so modifiers == 0.
            return Some(kitty_unicode_key_action(value, 0, meta_pref));
        }
        if byte != b'~' {
            return self.begin_control_sequence_discard(byte);
        }
        self.reset();
        if digit_count == 3 && value == 200 {
            return Some(Action::PasteStart);
        }
        if digit_count == 3 && value == 201 {
            return Some(Action::PasteEnd);
        }
        Some(tilde_action(value))
    }

    fn feed_ss3(&mut self, byte: u8) -> Option<Action> {
        let action = match byte {
            b'A' | b'B' | b'C' | b'D' => {
                if self.meta_pref {
                    modified_arrow_action(byte, 0, true).unwrap_or(Action::Ignore)
                } else {
                    plain_arrow_action(byte).unwrap_or(Action::Ignore)
                }
            }
            b'H' => Action::Home,
            b'F' => Action::End,
            b'p'..=b'y' => Action::RemappedByte(b'0' + (byte - b'p')),
            b'l' => Action::RemappedByte(b','),
            b'n' => Action::RemappedByte(b'.'),
            b'j' => Action::RemappedByte(b'*'),
            b'k' => Action::RemappedByte(b'+'),
            b'm' => Action::RemappedByte(b'-'),
            b'o' => Action::RemappedByte(b'/'),
            b'M' => Action::RemappedByte(b'\r'),
            b'X' => Action::RemappedByte(b'='),
            _ => return self.begin_control_sequence_discard(byte),
        };
        self.finish(action)
    }

    fn feed_csi_modifier(&mut self, byte: u8, keycode: u16, value: u16) -> Option<Action> {
        if byte.is_ascii_digit() {
            self.stage = Stage::CsiModifier {
                keycode,
                value: append_decimal_saturating(value, byte),
            };
            return None;
        }
        if byte == b';' {
            self.stage = Stage::CsiThird {
                modifier_param: value,
                value: 0,
            };
            return None;
        }
        if byte == b':' {
            self.stage = Stage::KittyKeyEventType {
                keycode,
                modifiers: value.saturating_sub(1),
                event_type: 0,
            };
            return None;
        }

        let meta_pref = self.meta_pref;
        let modifiers = value.saturating_sub(1);
        if byte == b'u' {
            self.reset();
            return Some(kitty_unicode_key_action(keycode, modifiers, meta_pref));
        }
        if byte == b'~' {
            self.reset();
            if keycode == 3 && modifiers & SUPER_MODIFIER != 0 {
                return Some(Action::DeleteToLineEnd);
            }
            if keycode == 3 && modifiers & (ALT_MODIFIER | CTRL_MODIFIER) != 0 {
                return Some(Action::DeleteWordRight);
            }
            if modifiers != 0 {
                return Some(match keycode {
                    1 | 7 => composer_move(
                        if modifiers & CTRL_MODIFIER != 0 {
                            MoveKind::DraftStart
                        } else {
                            MoveKind::LineStart
                        },
                        modifiers,
                    ),
                    4 | 8 => composer_move(
                        if modifiers & CTRL_MODIFIER != 0 {
                            MoveKind::DraftEnd
                        } else {
                            MoveKind::LineEnd
                        },
                        modifiers,
                    ),
                    5 => composer_move(MoveKind::PageUp, modifiers),
                    6 => composer_move(MoveKind::PageDown, modifiers),
                    _ => Action::Ignore,
                });
            }
            return Some(tilde_action(keycode));
        }
        if byte == b'Z' && modifiers != 0 {
            return self.finish(Action::TogglePermissionMode);
        }
        if let Some(action) = modified_arrow_action(byte, modifiers, meta_pref) {
            return self.finish(action);
        }
        match plain_navigation_action(byte) {
            Some(action) => self.finish(action),
            None => self.begin_control_sequence_discard(byte),
        }
    }

    fn feed_csi_third(&mut self, byte: u8, modifier_param: u16, value: u16) -> Option<Action> {
        if byte.is_ascii_digit() {
            self.stage = Stage::CsiThird {
                modifier_param,
                value: append_decimal_saturating(value, byte),
            };
            return None;
        }
        if byte == b'~' {
            let meta_pref = self.meta_pref;
            let modifiers = modifier_param.saturating_sub(1);
            self.reset();
            return Some(kitty_unicode_key_action(value, modifiers, meta_pref));
        }
        self.begin_control_sequence_discard(byte)
    }

    fn feed_sgr_button(&mut self, byte: u8) -> Option<Action> {
        if !self.note_sgr_mouse_byte() || self.mouse.sgr_bytes == SGR_MOUSE_MAX_BYTES {
            return self.finish(Action::Ignore);
        }
        if byte.is_ascii_digit() {
            self.mouse.button = append_decimal_saturating(self.mouse.button, byte);
            return None;
        }
        if byte == b';' {
            self.stage = Stage::SgrColumn;
            return None;
        }
        self.finish(Action::Ignore)
    }

    fn feed_sgr_column(&mut self, byte: u8) -> Option<Action> {
        if !self.note_sgr_mouse_byte() || self.mouse.sgr_bytes == SGR_MOUSE_MAX_BYTES {
            return self.finish(Action::Ignore);
        }
        if byte.is_ascii_digit() {
            self.mouse.column = append_decimal_saturating(self.mouse.column, byte);
            return None;
        }
        if byte == b';' {
            self.stage = Stage::SgrRow;
            return None;
        }
        self.finish(Action::Ignore)
    }

    fn feed_sgr_row(&mut self, byte: u8) -> Option<Action> {
        if !self.note_sgr_mouse_byte() {
            return self.finish(Action::Ignore);
        }
        if byte.is_ascii_digit() {
            if self.mouse.sgr_bytes == SGR_MOUSE_MAX_BYTES {
                return self.finish(Action::Ignore);
            }
            self.mouse.row = append_decimal_saturating(self.mouse.row, byte);
            return None;
        }
        let action = sgr_mouse_action(self.mouse.button, self.mouse.column, self.mouse.row, byte);
        self.finish(action)
    }

    fn note_sgr_mouse_byte(&mut self) -> bool {
        if self.mouse.sgr_bytes == SGR_MOUSE_MAX_BYTES {
            return false;
        }
        self.mouse.sgr_bytes += 1;
        true
    }

    fn finish(&mut self, action: Action) -> Option<Action> {
        self.reset();
        Some(action)
    }
}

fn append_decimal_saturating(value: u16, byte: u8) -> u16 {
    value.saturating_mul(10).saturating_add(u16::from(byte - b'0'))
}

fn composer_move(kind: MoveKind, modifiers: u16) -> Action {
    let intent = if modifiers & SHIFT_MODIFIER != 0 {
        MoveIntent::extending(kind)
    } else {
        MoveIntent::new(kind)
    };
    Action::ComposerShortcut(ShortcutAction::Move(intent))
}

fn modified_arrow_action(byte: u8, modifiers: u16, meta_pref: bool) -> Option<Action> {
    let kind = if modifiers & SUPER_MODIFIER != 0 {
        match byte {
            b'A' | b'H' => MoveKind::DraftStart,
            b'B' | b'F' => MoveKind::DraftEnd,
            b'C' => MoveKind::LineEnd,
            b'D' => MoveKind::LineStart,
            _ => return None,
        }
    } else if meta_pref || modifiers & ALT_MODIFIER != 0 {
        match byte {
            b'A' => MoveKind::ParagraphUp,
            b'B' => MoveKind::ParagraphDown,
            b'C' => MoveKind::WordRight,
            b'D' => MoveKind::WordLeft,
            _ => return None,
        }
    } else if modifiers & CTRL_MODIFIER != 0 {
        match byte {
            b'A' => MoveKind::VisualUp,
            b'B' => MoveKind::VisualDown,
            b'C' => MoveKind::WordRight,
            b'D' => MoveKind::WordLeft,
            b'H' => MoveKind::DraftStart,
            b'F' => MoveKind::DraftEnd,
            _ => return None,
        }
    } else if modifiers & SHIFT_MODIFIER != 0 {
        match byte {
            b'A' => MoveKind::VisualUp,
            b'B' => MoveKind::VisualDown,
            b'C' => MoveKind::CharacterRight,
            b'D' => MoveKind::CharacterLeft,
            b'H' => MoveKind::LineStart,
            b'F' => MoveKind::LineEnd,
            _ => return None,
        }
    } else {
        return None;
    };
    Some(composer_move(kind, modifiers))
}

fn plain_arrow_action(byte: u8) -> Option<Action> {
    Some(match byte {
        b'A' => Action::CursorUp,
        b'B' => Action::CursorDown,
        b'C' => Action::CursorRight,
        b'D' => Action::CursorLeft,
        _ => return None,
    })
}

fn plain_navigation_action(byte: u8) -> Option<Action> {
    Some(match byte {
        b'A' => Action::CursorUp,
        b'B' => Action::CursorDown,
        b'C' => Action::CursorRight,
        b'D' => Action::CursorLeft,
        b'H' => Action::Home,
        b'F' => Action::End,
        _ => return None,
    })
}

fn tilde_action(keycode: u16) -> Action {
    match keycode {
        1 | 7 => Action::Home,
        3 => Action::DeleteNext,
        4 | 8 => Action::End,
        5 => Action::PageUp,
        6 => Action::PageDown,
        _ => Action::Ignore,
    }
}

fn ctrl_o_key_action(meta_pref: bool, modifiers: u16) -> Action {
    if !meta_pref && modifiers == CTRL_MODIFIER {
        Action::ToggleFullTranscript
    } else {
        Action::Ignore
    }
}

fn keypad_character(keycode: u16) -> Option<u8> {
    Some(match keycode {
        57_399..=57_408 => b'0' + u8::try_from(keycode - 57_399).ok()?,
        57_409 => b'.',
        57_410 => b'/',
        57_411 => b'*',
        57_412 => b'-',
        57_413 => b'+',
        57_415 => b'=',
        _ => return None,
    })
}

fn keypad_navigation(keycode: u16) -> Option<u8> {
    Some(match keycode {
        57_417 => b'D',
        57_418 => b'C',
        57_419 => b'A',
        57_420 => b'B',
        57_423 => b'H',
        57_424 => b'F',
        _ => return None,
    })
}

fn kitty_unicode_key_action(keycode: u16, modifiers: u16, meta_pref: bool) -> Action {
    // Caps Lock (bit 6) and Num Lock (bit 7) are lock states, not modifiers.
    let modifiers = modifiers & 0x3F;
    if keycode == 27 && modifiers == 0 {
        return Action::Escape;
    }
    if modifiers & !KEYPAD_SUPPORTED_MODIFIERS == 0 {
        if let Some(byte) = keypad_character(keycode) {
            if !meta_pref && modifiers & !SHIFT_MODIFIER == 0 {
                return Action::RemappedByte(byte);
            }
        } else if let Some(letter) = keypad_navigation(keycode) {
            return modified_arrow_action(letter, modifiers, meta_pref)
                .or_else(|| plain_navigation_action(letter))
                .unwrap_or(Action::Ignore);
        } else {
            match keycode {
                57_421 | 57_422 => {
                    if modifiers != 0 {
                        return composer_move(
                            if keycode == 57_421 {
                                MoveKind::PageUp
                            } else {
                                MoveKind::PageDown
                            },
                            modifiers,
                        );
                    }
                    return if keycode == 57_421 {
                        Action::PageUp
                    } else {
                        Action::PageDown
                    };
                }
                57_414 => return kitty_unicode_key_action(13, modifiers, meta_pref),
                57_426 => {
                    return if modifiers & SUPER_MODIFIER != 0 {
                        Action::DeleteToLineEnd
                    } else if modifiers & (ALT_MODIFIER | CTRL_MODIFIER) != 0 {
                        Action::DeleteWordRight
                    } else if modifiers == 0 {
                        Action::DeleteNext
                    } else {
                        Action::Ignore
                    };
                }
                _ => {}
            }
        }
    }
    if matches!(keycode, KITTY_UP_KEY | KITTY_DOWN_KEY) {
        if meta_pref || modifiers != 0 {
            return modified_arrow_action(if keycode == KITTY_UP_KEY { b'A' } else { b'B' }, modifiers, meta_pref)
                .unwrap_or(Action::Ignore);
        }
        return if keycode == KITTY_UP_KEY {
            Action::CursorUp
        } else {
            Action::CursorDown
        };
    }
    if keycode == 13 && modifiers == CTRL_MODIFIER && !meta_pref {
        return Action::RemappedByte(b'\r');
    }
    if keycode == 13 && modifiers & (SHIFT_MODIFIER | ALT_MODIFIER) != 0 {
        return Action::InsertNewline;
    }
    if keycode == u16::from(b' ') && modifiers == SHIFT_MODIFIER && !meta_pref {
        return Action::RemappedByte(b' ');
    }
    if matches!(keycode, 65 | 97) && modifiers & SUPER_MODIFIER != 0 {
        return Action::ComposerShortcut(ShortcutAction::SelectAll);
    }
    if matches!(keycode, 67 | 99) && modifiers & SUPER_MODIFIER != 0 {
        return Action::ComposerShortcut(ShortcutAction::CopySelection);
    }
    if matches!(keycode, 88 | 120) && modifiers & SUPER_MODIFIER != 0 {
        return Action::ComposerShortcut(ShortcutAction::CutSelection);
    }
    if matches!(keycode, 90 | 122) && modifiers & SUPER_MODIFIER != 0 {
        return Action::ComposerShortcut(if modifiers & SHIFT_MODIFIER != 0 {
            ShortcutAction::Redo
        } else {
            ShortcutAction::Undo
        });
    }
    if modifiers & (SHIFT_MODIFIER | CTRL_MODIFIER) == SHIFT_MODIFIER | CTRL_MODIFIER {
        let kind = match keycode {
            65 | 97 => Some(MoveKind::LineStart),
            66 | 98 => Some(MoveKind::CharacterLeft),
            69 | 101 => Some(MoveKind::LineEnd),
            70 | 102 => Some(MoveKind::CharacterRight),
            _ => None,
        };
        if let Some(kind) = kind {
            return composer_move(kind, modifiers);
        }
    }
    if keycode == u16::from(b'b') && modifiers & ALT_MODIFIER != 0 {
        return if modifiers & SHIFT_MODIFIER != 0 {
            composer_move(MoveKind::WordLeft, modifiers)
        } else {
            Action::WordLeft
        };
    }
    if keycode == u16::from(b'f') && modifiers & ALT_MODIFIER != 0 {
        return if modifiers & SHIFT_MODIFIER != 0 {
            composer_move(MoveKind::WordRight, modifiers)
        } else {
            Action::WordRight
        };
    }
    if matches!(keycode, 68 | 100) && (meta_pref || modifiers & ALT_MODIFIER != 0) {
        return Action::DeleteWordRight;
    }
    if matches!(keycode, 79 | 111) {
        return ctrl_o_key_action(meta_pref, modifiers);
    }
    if matches!(keycode, 82 | 114) && modifiers & SUPER_MODIFIER != 0 {
        return Action::OpenAllSessions;
    }
    if keycode == 9 && modifiers & SHIFT_MODIFIER != 0 {
        return Action::TogglePermissionMode;
    }
    if modifiers & CTRL_MODIFIER != 0 {
        if keycode == u16::from(b'_') {
            return Action::RemappedByte(31);
        }
        if let Ok(keycode) = u8::try_from(keycode) {
            if keycode.is_ascii_lowercase() {
                return Action::RemappedByte(keycode - 96);
            }
            if keycode.is_ascii_uppercase() {
                return Action::RemappedByte(keycode - 64);
            }
        }
    }
    if keycode == 127 && modifiers & SUPER_MODIFIER != 0 {
        return Action::DeleteToLineStart;
    }
    if keycode == 127 && modifiers & (ALT_MODIFIER | CTRL_MODIFIER) != 0 {
        return Action::DeleteWordLeft;
    }
    match keycode {
        13 => Action::RemappedByte(b'\r'),
        9 => Action::RemappedByte(b'\t'),
        127 => Action::RemappedByte(127),
        _ => Action::Ignore,
    }
}

fn sgr_mouse_action(button: u16, column: u16, row: u16, terminator: u8) -> Action {
    if column == 0 || row == 0 {
        return Action::Ignore;
    }
    if button & 64 != 0 {
        if terminator != b'M' {
            return Action::Ignore;
        }
        return match button & 0b11 {
            0 => Action::MouseWheel(MouseWheel::Up),
            1 => Action::MouseWheel(MouseWheel::Down),
            _ => Action::Ignore,
        };
    }
    if button & 0b11 != 0 {
        return Action::Ignore;
    }
    let kind = if terminator == b'm' {
        MousePointerKind::Release
    } else if terminator == b'M' && button & 32 != 0 {
        MousePointerKind::Drag
    } else if terminator == b'M' {
        MousePointerKind::Press
    } else {
        return Action::Ignore;
    };
    Action::MousePointer(MousePointer {
        kind,
        column,
        row,
        modifiers: Modifiers {
            shift: button & 4 != 0,
            alt: button & 8 != 0,
            ctrl: button & 16 != 0,
        },
    })
}

pub(crate) fn control_byte_feature_action(byte: u8) -> Option<Action> {
    match byte {
        15 => Some(Action::ToggleFullTranscript),
        16 => Some(Action::OpenModelCatalog),
        _ => None,
    }
}
