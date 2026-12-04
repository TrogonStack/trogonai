//! Pacing for streamed assistant text.
//!
//! The pacer keeps terminal control sequences and UTF-8 byte sequences intact
//! while emitting complete rendered blocks atomically. It also owns a finished
//! turn until the final presentation bytes have been emitted.

use std::time::Duration;

use crate::constants::BOUNDARY_REPLACEMENT;
pub use trogonai_harness_render::sgr_state::SgrState;
use trogonai_harness_types::history::{FinishedPrompt, HistoryTurn};
use trogonai_harness_types::{TurnPresentationOutcome, TurnTokens};

/// Whether a deferred turn has been committed to history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeferredFinishCommit {
    /// History did not take ownership, so the pacer must retain the turn.
    Uncommitted,
    /// History accepted the turn, so its pending presentation may be discarded.
    Committed,
}

/// Receives a deferred turn while a visual epoch is being replaced.
pub trait DeferredPresentationCallbacks {
    /// An error returned while trying to append the turn.
    type Error;

    /// Attempts to append the deferred turn without taking it from the pacer.
    fn append_history(&mut self, finished: &FinishedPrompt) -> Result<DeferredFinishCommit, Self::Error>;
}

/// Whether all pending bytes could be emitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlushResult {
    /// The pending byte buffer is empty.
    Drained,
    /// An incomplete control or UTF-8 sequence remains buffered.
    Blocked,
}

/// Whether history accepted a finished turn after its presentation drained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishResult<E = ()> {
    /// History accepted the finished turn.
    Committed,
    /// Presentation completed but history rejected retaining it.
    PresentationFailed(E),
}

/// Receives paced bytes and the finished turn that follows them.
pub trait TickCallbacks {
    /// An error returned by either callback.
    type Error;

    /// Emits one atomic presentation chunk.
    fn emit(&mut self, text: &[u8]) -> Result<(), Self::Error>;

    /// Accepts the finished turn after its presentation has drained.
    fn finish(&mut self, finished: FinishedPrompt) -> Result<FinishResult<Self::Error>, Self::Error>;
}

/// Buffered assistant presentation and its deferred completion.
#[derive(Debug, Default)]
pub struct AssistantPacer {
    pending: Vec<u8>,
    deferred_turn: Option<FinishedPrompt>,
    deferred_started_at: Option<Duration>,
    sgr: SgrState,
}

impl AssistantPacer {
    /// Returns whether text or a deferred completion still awaits presentation.
    #[must_use]
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty() || self.deferred_turn.is_some()
    }

    /// Returns whether the deferred tail is a completed assistant turn with usage.
    #[must_use]
    pub fn has_completed_assistant_presentation_tail(&self) -> bool {
        let Some(finished) = self.deferred_turn.as_ref() else {
            return false;
        };
        finished.terminal_outcome == Some(TurnPresentationOutcome::Completed)
            && finished.summary.is_some()
            && matches!(&finished.turn, HistoryTurn::Assistant(_))
    }

    /// Returns token progress for a completed assistant presentation tail.
    #[must_use]
    pub fn completed_assistant_presentation_token_progress(&self) -> Option<TurnTokens> {
        self.has_completed_assistant_presentation_tail()
            .then(|| self.deferred_turn.as_ref()?.summary.as_ref().map(|value| value.tokens))
            .flatten()
    }

    /// Adds streamed bytes to the pending presentation.
    pub fn enqueue(&mut self, text: &[u8]) {
        if text.is_empty() {
            return;
        }
        self.pending.extend_from_slice(text);
    }

    /// Excludes time spent in another interaction from the next pacing budget.
    pub fn pause(&mut self, _: Duration) {}

    /// Retints queued and active inline-code foreground styling.
    pub fn retheme_inline_code(&mut self, light: bool) {
        let dark = trogonai_harness_text::theme::Theme::trogonai_dark().inline_code_open;
        let light_open = trogonai_harness_text::theme::Theme::trogonai_light().inline_code_open;
        let (from, to) = if light {
            (dark.as_bytes(), light_open.as_bytes())
        } else {
            (light_open.as_bytes(), dark.as_bytes())
        };
        debug_assert_eq!(from.len(), to.len());

        let mut index = 0;
        while index + from.len() <= self.pending.len() {
            if self.pending[index..].starts_with(from) {
                self.pending[index..index + to.len()].copy_from_slice(to);
                index += to.len();
            } else {
                index += 1;
            }
        }
    }

    /// Defers a finished turn while presentation bytes remain.
    ///
    /// Returns `true` when the turn is held until presentation drains.
    pub fn defer_finish(&mut self, finished: FinishedPrompt) -> bool {
        if self.pending.is_empty() {
            return false;
        }
        self.deferred_turn = Some(finished);
        self.deferred_started_at = None;
        true
    }

    /// Drops pending presentation and any deferred finished turn.
    pub fn clear(&mut self) {
        self.pending.clear();
        self.deferred_turn = None;
        self.deferred_started_at = None;
        self.sgr = SgrState::default();
    }

    /// Discards presentation after history commits its deferred turn.
    ///
    /// An uncommitted result or callback error leaves all state intact.
    pub fn discard_deferred_presentation_for_visual_epoch<C>(&mut self, callbacks: &mut C) -> Result<bool, C::Error>
    where
        C: DeferredPresentationCallbacks + ?Sized,
    {
        let Some(finished) = self.deferred_turn.as_ref() else {
            return Ok(true);
        };
        if callbacks.append_history(finished)? == DeferredFinishCommit::Uncommitted {
            return Ok(false);
        }
        self.deferred_turn = None;
        self.pending.clear();
        self.deferred_started_at = None;
        self.sgr = SgrState::default();
        Ok(true)
    }

    /// Emits the next complete pending block and may finish a deferred turn.
    pub fn tick<C>(&mut self, now: Duration, callbacks: &mut C) -> Result<(), C::Error>
    where
        C: TickCallbacks + ?Sized,
    {
        if self.pending.is_empty() {
            return self.fire_deferred_finish(now, callbacks);
        }

        if self.deferred_turn.is_some() && self.deferred_started_at.is_none() {
            self.deferred_started_at = Some(now);
        }

        if self.emit_pending_block(callbacks)? == FlushResult::Drained || self.deferred_turn.is_some() {
            if !self.pending.is_empty() {
                self.neutralize_incomplete_tail(callbacks)?;
            }
            self.fire_deferred_finish(now, callbacks)?;
        }
        Ok(())
    }

    /// Flushes the terminal boundary and then delivers a deferred completion.
    pub fn flush_presentation_at_boundary<C>(&mut self, now: Duration, callbacks: &mut C) -> Result<(), C::Error>
    where
        C: TickCallbacks + ?Sized,
    {
        if !self.pending.is_empty() {
            match self.emit_pending_block(callbacks)? {
                FlushResult::Drained => {}
                FlushResult::Blocked => self.neutralize_incomplete_tail(callbacks)?,
            }
        }
        self.fire_deferred_finish(now, callbacks)
    }

    fn emit_pending_block<C>(&mut self, callbacks: &mut C) -> Result<FlushResult, C::Error>
    where
        C: TickCallbacks + ?Sized,
    {
        self.emit_complete_prefix(callbacks)?;
        if self.pending.is_empty() {
            Ok(FlushResult::Drained)
        } else {
            Ok(FlushResult::Blocked)
        }
    }

    fn neutralize_incomplete_tail<C>(&mut self, callbacks: &mut C) -> Result<(), C::Error>
    where
        C: TickCallbacks + ?Sized,
    {
        assert!(!self.pending.is_empty());
        callbacks.emit(BOUNDARY_REPLACEMENT)?;
        self.pending.clear();
        self.sgr = SgrState::default();
        Ok(())
    }

    fn fire_deferred_finish<C>(&mut self, now: Duration, callbacks: &mut C) -> Result<(), C::Error>
    where
        C: TickCallbacks + ?Sized,
    {
        let Some(finished) = self.deferred_turn.as_mut() else {
            return Ok(());
        };
        let started_at = self.deferred_started_at.unwrap_or(now);
        if let (Some(summary), Some(elapsed)) = (
            finished.summary.as_mut(),
            now.checked_sub(started_at).filter(|elapsed| *elapsed > Duration::ZERO),
        ) {
            let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
            summary.duration += Duration::from_millis(elapsed_ms);
        }
        let callback_finished = finished.clone();
        match callbacks.finish(callback_finished)? {
            FinishResult::Committed => {
                self.deferred_turn = None;
                self.deferred_started_at = None;
                Ok(())
            }
            FinishResult::PresentationFailed(error) => {
                self.deferred_turn = None;
                self.deferred_started_at = None;
                Err(error)
            }
        }
    }

    fn emit_complete_prefix<C>(&mut self, callbacks: &mut C) -> Result<(), C::Error>
    where
        C: TickCallbacks + ?Sized,
    {
        let index = self.emittable_prefix_len();
        if index == 0 {
            return Ok(());
        }

        if self.sgr.is_active() {
            let mut prefix = [0_u8; 48];
            let reset = b"\x1b[0m";
            prefix[..reset.len()].copy_from_slice(reset);
            let opens = self.sgr.write_opens(&mut prefix[reset.len()..]);
            callbacks.emit(&prefix[..reset.len() + opens])?;
        }

        callbacks.emit(&self.pending[..index])?;
        self.update_sgr_from_emitted(index);
        self.consume(index);
        Ok(())
    }

    fn emittable_prefix_len(&self) -> usize {
        let mut index = 0;
        while index < self.pending.len() {
            let first = self.pending[index];
            if first == 0x1b {
                let end = ansi_end_for_bytes(&self.pending, index);
                if end > index {
                    if !ansi_sequence_complete(&self.pending, index, end) {
                        break;
                    }
                    index = end;
                    continue;
                }
            }

            let byte_len = utf8_sequence_len(first);
            if index + byte_len > self.pending.len() {
                break;
            }
            index += byte_len;
        }
        index
    }

    fn update_sgr_from_emitted(&mut self, byte_count: usize) {
        let bytes = &self.pending[..byte_count];
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] == 0x1b {
                let end = ansi_end_for_bytes(bytes, index);
                if end > index {
                    self.sgr.apply(&bytes[index..end]);
                }
                index = if end > index { end } else { index + 1 };
            } else {
                index += 1;
            }
        }
    }

    fn consume(&mut self, byte_count: usize) {
        let remaining = self.pending.len() - byte_count;
        self.pending.copy_within(byte_count.., 0);
        self.pending.truncate(remaining);
    }
}

fn ansi_end_for_bytes(bytes: &[u8], start: usize) -> usize {
    if bytes.get(start) != Some(&0x1b) {
        return start;
    }
    let Some(kind) = bytes.get(start + 1) else {
        return bytes.len();
    };

    match kind {
        b'[' => bytes[start + 2..]
            .iter()
            .position(|byte| (b'@'..=b'~').contains(byte))
            .map_or(bytes.len(), |offset| start + 2 + offset + 1),
        b']' => {
            let mut cursor = start + 2;
            while cursor < bytes.len() {
                if bytes[cursor] == 0x07 {
                    return cursor + 1;
                }
                if bytes[cursor] == 0x1b && bytes.get(cursor + 1) == Some(&b'\\') {
                    return cursor + 2;
                }
                cursor += 1;
            }
            bytes.len()
        }
        _ => (start + 2).min(bytes.len()),
    }
}

fn ansi_sequence_complete(bytes: &[u8], start: usize, end: usize) -> bool {
    if end <= start + 1 || start + 1 >= bytes.len() {
        return false;
    }
    match bytes[start + 1] {
        b'[' => end > start + 2 && (b'@'..=b'~').contains(&bytes[end - 1]),
        b']' => {
            if end <= start + 2 {
                return false;
            }
            bytes[end - 1] == 0x07 || (end >= start + 4 && bytes[end - 2] == 0x1b && bytes[end - 1] == b'\\')
        }
        _ => end == start + 2,
    }
}

const fn utf8_sequence_len(first: u8) -> usize {
    match first {
        0x00..=0x7f | 0x80..=0xbf | 0xf8..=0xff => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
    }
}

#[cfg(test)]
#[path = "assistant_pacer_tests.rs"]
mod tests;
