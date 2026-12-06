//! The blocking terminal-input loop.

use core::fmt;

use crate::constants::{INPUT_BUFFER_BYTES, MAX_INPUT_READS_PER_FACT_COLLECTION};
use trogonai_harness_host::terminal_input::{PollTimeout, TerminalInput, TerminalInputError, TerminalPoll};
use trogonai_harness_host::{Tracer, trace_log};

enum ReadyInputResult {
    Eof,
    Polled { poll: TerminalPoll, input_reads: usize },
}

/// Why the event loop stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExitCause {
    /// Application state requested an orderly exit.
    RequestedExit,
    /// The terminal input stream reached EOF, hung up, or reported an error.
    InputClosed,
}

/// The application behavior driven by [`EventLoop`].
///
/// This is the Rust replacement for `EventLoopCallbacks`. The exit flag belongs
/// to the implementation rather than being passed separately, so a callback
/// that requests exit and the loop's subsequent check cannot disagree about
/// which state they observe.
pub trait EventLoopCallbacks {
    /// An error raised while advancing or rendering application state.
    type Error: From<TerminalInputError> + fmt::Display;

    /// Collects facts that arrived since the previous frame.
    fn collect_facts(&mut self) -> Result<(), Self::Error>;

    /// Returns the next input byte collected while gathering facts.
    fn next_collected_byte(&mut self) -> Option<u8>;

    /// Applies one terminal input byte.
    fn handle_byte(&mut self, byte: u8) -> Result<(), Self::Error>;

    /// Settles delivery state after all currently ready input was handled.
    fn settle_delivery_epoch(&mut self) -> Result<(), Self::Error>;

    /// Commits the next terminal frame.
    fn commit_frame(&mut self) -> Result<(), Self::Error>;

    /// Whether application state has requested exit.
    fn exit_requested(&self) -> bool;

    /// Records bytes read directly from the terminal.
    ///
    /// Keeping recording behind the callback lets the composition layer own the recorder and
    /// its output sink.
    fn record_input(&mut self, bytes: &[u8]);

    /// Resolves the timeout for the next blocking poll.
    fn poll_timeout(&mut self, default: PollTimeout) -> PollTimeout {
        default
    }

    /// Whether the byte just handled has to reach the terminal before the
    /// next byte. A scrolled info panel uses this so a buffered repeat cannot
    /// skip a line.
    fn pause_input_for_frame(&self) -> bool {
        false
    }
}

/// Drives application callbacks from a terminal input capability.
pub struct EventLoop<'host> {
    terminal: &'host dyn TerminalInput,
    tracer: &'host Tracer,
}

impl<'host> EventLoop<'host> {
    /// Builds a loop over `terminal`, writing non-fatal final-commit failures
    /// to `tracer`.
    #[must_use]
    pub const fn new(terminal: &'host dyn TerminalInput, tracer: &'host Tracer) -> Self {
        Self { terminal, tracer }
    }

    /// Handles input that is ready now without collecting another fact pass.
    ///
    /// # Errors
    ///
    /// Returns terminal-input and callback failures.
    pub fn pump_ready_input<C>(&self, callbacks: &mut C) -> Result<Option<ExitCause>, C::Error>
    where
        C: EventLoopCallbacks,
    {
        let mut handled_input = false;

        while let Some(byte) = callbacks.next_collected_byte() {
            handled_input = true;
            callbacks.handle_byte(byte)?;
            if callbacks.exit_requested() {
                return Ok(Some(ExitCause::RequestedExit));
            }
            if callbacks.pause_input_for_frame() {
                callbacks.commit_frame()?;
            }
        }

        let result = self.read_ready_input(callbacks)?;
        let ReadyInputResult::Polled { poll, input_reads } = result else {
            return Ok(Some(ExitCause::InputClosed));
        };
        if let Some(cause) = self.classify_closed(callbacks, poll, input_reads, "hangup") {
            return Ok(Some(cause));
        }
        if poll.is_readable() {
            callbacks.commit_frame()?;
            return Ok(None);
        }
        if callbacks.exit_requested() {
            return Ok(Some(ExitCause::RequestedExit));
        }
        if handled_input || input_reads > 0 {
            callbacks.settle_delivery_epoch()?;
            callbacks.commit_frame()?;
        }
        Ok(None)
    }

    /// Runs until application state requests exit or terminal input closes.
    ///
    /// # Errors
    ///
    /// Returns terminal-input and callback failures.
    pub fn run<C>(&self, poll_timeout: PollTimeout, callbacks: &mut C) -> Result<ExitCause, C::Error>
    where
        C: EventLoopCallbacks,
    {
        while !callbacks.exit_requested() {
            callbacks.collect_facts()?;
            if callbacks.exit_requested() {
                return Ok(ExitCause::RequestedExit);
            }

            while let Some(byte) = callbacks.next_collected_byte() {
                callbacks.handle_byte(byte)?;
                if callbacks.exit_requested() {
                    return Ok(ExitCause::RequestedExit);
                }
                if callbacks.pause_input_for_frame() {
                    callbacks.commit_frame()?;
                }
            }

            let timeout = callbacks.poll_timeout(poll_timeout);
            let mut poll = self.terminal.poll_input(timeout).map_err(C::Error::from)?;
            let mut input_reads = 0;
            while poll.is_readable() && input_reads < MAX_INPUT_READS_PER_FACT_COLLECTION {
                let read = self.read_once(callbacks)?;
                if read == 0 {
                    if input_reads > 0 {
                        self.attempt_final_frame_commit(callbacks, "eof");
                    }
                    return Ok(ExitCause::InputClosed);
                }
                input_reads += 1;
                if callbacks.exit_requested() {
                    return Ok(ExitCause::RequestedExit);
                }
                poll = self
                    .terminal
                    .poll_input(PollTimeout::Immediate)
                    .map_err(C::Error::from)?;
            }

            if poll.is_readable() {
                callbacks.commit_frame()?;
                continue;
            }
            if poll.is_closed() {
                if input_reads > 0 {
                    self.attempt_final_frame_commit(callbacks, "hangup");
                }
                return Ok(ExitCause::InputClosed);
            }

            callbacks.settle_delivery_epoch()?;
            callbacks.commit_frame()?;
        }
        Ok(ExitCause::RequestedExit)
    }

    fn read_ready_input<C>(&self, callbacks: &mut C) -> Result<ReadyInputResult, C::Error>
    where
        C: EventLoopCallbacks,
    {
        let mut poll = self
            .terminal
            .poll_input(PollTimeout::Immediate)
            .map_err(C::Error::from)?;
        let mut input_reads = 0;
        while poll.is_readable() && input_reads < MAX_INPUT_READS_PER_FACT_COLLECTION {
            let read = self.read_once(callbacks)?;
            if read == 0 {
                if input_reads > 0 {
                    self.attempt_final_frame_commit(callbacks, "eof");
                }
                return Ok(ReadyInputResult::Eof);
            }
            input_reads += 1;
            if callbacks.exit_requested() {
                return Ok(ReadyInputResult::Polled { poll, input_reads });
            }
            poll = self
                .terminal
                .poll_input(PollTimeout::Immediate)
                .map_err(C::Error::from)?;
        }
        Ok(ReadyInputResult::Polled { poll, input_reads })
    }

    fn read_once<C>(&self, callbacks: &mut C) -> Result<usize, C::Error>
    where
        C: EventLoopCallbacks,
    {
        let mut buffer = [0_u8; INPUT_BUFFER_BYTES];
        let read = self.terminal.read(&mut buffer).map_err(C::Error::from)?;
        callbacks.record_input(&buffer[..read]);
        for &byte in &buffer[..read] {
            callbacks.handle_byte(byte)?;
            if callbacks.exit_requested() {
                break;
            }
            if callbacks.pause_input_for_frame() {
                callbacks.commit_frame()?;
            }
        }
        Ok(read)
    }

    fn classify_closed<C>(
        &self,
        callbacks: &mut C,
        poll: TerminalPoll,
        input_reads: usize,
        reason: &'static str,
    ) -> Option<ExitCause>
    where
        C: EventLoopCallbacks,
    {
        if callbacks.exit_requested() {
            return Some(ExitCause::RequestedExit);
        }
        if poll.is_closed() {
            if input_reads > 0 {
                self.attempt_final_frame_commit(callbacks, reason);
            }
            return Some(ExitCause::InputClosed);
        }
        None
    }

    fn attempt_final_frame_commit<C>(&self, callbacks: &mut C, reason: &'static str)
    where
        C: EventLoopCallbacks,
    {
        if let Err(error) = callbacks.commit_frame() {
            trace_log!(
                self.tracer,
                "event_loop",
                "final_frame_commit_failed reason={reason} err={error}"
            );
        }
    }
}

#[cfg(test)]
#[path = "event_loop_tests.rs"]
mod tests;
