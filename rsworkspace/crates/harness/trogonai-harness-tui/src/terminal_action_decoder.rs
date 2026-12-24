//! Terminal byte decoding with cancellation captured at each escape boundary.

use trogonai_harness_agent::terminal_input::{
    DecodedTerminalAction, RawTerminalInput, TerminalInputEvent, TerminalInputIngress,
};
use trogonai_harness_input::{Action, TerminalDecodeContext};
use trogonai_harness_types::UnixMillis;

use crate::constants::MOUSE_REPORT_ESCAPE_TIMEOUT_MS;
use crate::escape_parser::{EscapeParser, MouseReportDiscardResult, control_byte_feature_action};
use crate::shortcuts;

/// A paste byte retains its owner's input buffer without invoking key routing.
#[must_use]
pub fn paste_byte_ingress(byte: u8) -> TerminalInputIngress {
    let mut ingress = TerminalInputIngress::default();
    ingress.set_event(TerminalInputEvent::PasteByte(byte));
    ingress
}

/// Preserves an incomplete terminal sequence across reads and routing boundaries.
#[derive(Debug, Default)]
pub struct TerminalActionDecoder {
    parser: EscapeParser,
    started_at: Option<UnixMillis>,
    cancel_pending: bool,
}

impl TerminalActionDecoder {
    /// Discards an incomplete sequence and its captured cancellation.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Whether subsequent bytes or a timeout can resolve a pending sequence.
    #[must_use]
    pub const fn has_pending(&self) -> bool {
        self.parser.has_pending()
    }

    /// Produces at most one routing event; any replay waits for that event's routing.
    pub fn feed(&mut self, byte: u8, context: TerminalDecodeContext) -> TerminalInputIngress {
        if context.paste_active {
            return paste_byte_ingress(byte);
        }
        let mut ingress = TerminalInputIngress::default();
        if byte < 0x80 {
            ingress.interrupt_pending_text();
        }
        if byte == 0x1b && !self.has_pending() {
            self.begin_escape(context.now, context.cancel_pending);
            return ingress;
        }
        if self.parser.is_mouse_report_discard() {
            match self.parser.consume_mouse_report_discard_byte(byte) {
                MouseReportDiscardResult::Pending => self.started_at = Some(context.now),
                MouseReportDiscardResult::ReportEnd | MouseReportDiscardResult::Bound => {
                    self.finish_escape();
                }
                MouseReportDiscardResult::Restart => {
                    self.started_at = Some(context.now);
                    self.cancel_pending = context.cancel_pending;
                }
            }
            return ingress;
        }
        if self.has_pending() {
            let was_bare_escape = self.parser.is_bare_escape();
            let was_legacy_payload = self.parser.is_legacy_x10_payload();
            let action = self.parser.feed(byte);
            if byte == 0x1b && !was_legacy_payload {
                self.started_at = Some(context.now);
                self.cancel_pending = context.cancel_pending;
                return ingress;
            }
            if self.has_pending() {
                self.started_at = Some(context.now);
            }
            if was_bare_escape
                && !self.has_pending()
                && matches!(action, None | Some(Action::Ignore))
                && should_replay_control_after_bare_escape(byte)
            {
                append_action(&mut ingress, Action::Escape, self.take_cancel_pending());
                ingress.replay_after_routing(byte);
                return ingress;
            }
            if let Some(action) = action {
                append_action(&mut ingress, action, self.take_cancel_pending());
                return ingress;
            }
            if !self.has_pending() {
                self.take_cancel_pending();
                append_action(&mut ingress, Action::Ignore, false);
            }
            return ingress;
        }
        if let Some(action) = control_byte_feature_action(byte) {
            append_action(&mut ingress, action, false);
        } else {
            append_raw(&mut ingress, byte);
        }
        ingress
    }

    /// Resolves quiet input, discarding every incomplete control and mouse report.
    ///
    /// Saturating arithmetic keeps elapsed-time comparison defined across the full timestamp range.
    pub fn flush(&mut self, now: UnixMillis, timeout_ms: i64, paste_active: bool) -> TerminalInputIngress {
        let mut ingress = TerminalInputIngress::default();
        if !self.has_pending() {
            return ingress;
        }
        let timeout_ms = if self.parser.is_mouse_report_payload() {
            timeout_ms.max(MOUSE_REPORT_ESCAPE_TIMEOUT_MS)
        } else {
            timeout_ms
        };
        // A pending sequence always has a start time; without one, it is flushed now.
        let elapsed = self.started_at.map_or(i128::MAX, |started_at| {
            i128::from(now.as_millis()) - i128::from(started_at.as_millis())
        });
        if elapsed < i128::from(timeout_ms) {
            return ingress;
        }
        if paste_active || self.parser.is_control_sequence_discard() || self.parser.is_mouse_report_discard() {
            self.reset();
            return ingress;
        }
        if self.parser.begin_mouse_report_discard() {
            self.cancel_pending = false;
            self.started_at = self.has_pending().then_some(now);
            return ingress;
        }
        if !self.parser.is_bare_escape_stage() {
            self.reset();
            return ingress;
        }
        let cancel_pending = self.cancel_pending;
        self.reset();
        append_action(&mut ingress, Action::Escape, cancel_pending);
        ingress
    }

    fn begin_escape(&mut self, now: UnixMillis, cancel_pending: bool) {
        self.parser.begin();
        self.started_at = Some(now);
        self.cancel_pending = cancel_pending;
    }

    fn finish_escape(&mut self) {
        self.started_at = None;
        self.cancel_pending = false;
    }

    fn take_cancel_pending(&mut self) -> bool {
        if !self.has_pending() {
            self.started_at = None;
        }
        std::mem::take(&mut self.cancel_pending)
    }
}

fn append_raw(ingress: &mut TerminalInputIngress, byte: u8) {
    let mut raw = RawTerminalInput::new(byte);
    raw.composer_shortcut = shortcuts::from_control_byte(byte);
    ingress.set_event(TerminalInputEvent::Raw(raw));
}

fn append_action(ingress: &mut TerminalInputIngress, action: Action, cancel_pending: bool) {
    let mut decoded = DecodedTerminalAction::new(action);
    decoded.composer_shortcut = shortcuts::from_escape_action(action);
    decoded.cancel_pending = cancel_pending;
    ingress.set_event(TerminalInputEvent::Action(decoded));
}

fn should_replay_control_after_bare_escape(byte: u8) -> bool {
    shortcuts::from_control_byte(byte).is_some() || matches!(byte, 3 | 7 | 12 | 15 | 16 | 22 | 24)
}

#[cfg(test)]
#[path = "terminal_action_decoder_unit_tests.rs"]
mod tests;
