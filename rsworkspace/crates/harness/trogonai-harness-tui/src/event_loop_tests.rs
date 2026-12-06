use core::cell::{Cell, RefCell};
use core::time::Duration;
use std::collections::VecDeque;
use std::sync::OnceLock;

use super::*;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
enum TestError {
    #[error(transparent)]
    Terminal(#[from] TerminalInputError),
    #[error("unexpected callback")]
    Unexpected,
    #[error("final commit failed")]
    FinalCommit,
}

struct Terminal {
    reads: RefCell<VecDeque<Vec<u8>>>,
    close_when_drained: bool,
    always_readable: bool,
    polls: Cell<usize>,
    timeouts: RefCell<Vec<PollTimeout>>,
}

impl Terminal {
    fn open(reads: &[&[u8]]) -> Self {
        Self {
            reads: RefCell::new(reads.iter().map(|read| read.to_vec()).collect()),
            close_when_drained: false,
            always_readable: false,
            polls: Cell::new(0),
            timeouts: RefCell::new(Vec::new()),
        }
    }

    fn closing(reads: &[&[u8]]) -> Self {
        Self {
            close_when_drained: true,
            ..Self::open(reads)
        }
    }

    fn always_readable() -> Self {
        Self {
            always_readable: true,
            ..Self::open(&[])
        }
    }
}

impl TerminalInput for Terminal {
    fn poll_input(&self, timeout: PollTimeout) -> Result<TerminalPoll, TerminalInputError> {
        self.polls.set(self.polls.get() + 1);
        self.timeouts.borrow_mut().push(timeout);
        if self.always_readable || !self.reads.borrow().is_empty() {
            Ok(TerminalPoll::readable())
        } else if self.close_when_drained {
            Ok(TerminalPoll::hung_up())
        } else {
            Ok(TerminalPoll::default())
        }
    }

    fn read(&self, out: &mut [u8]) -> Result<usize, TerminalInputError> {
        if self.always_readable {
            out[0] = b'x';
            return Ok(1);
        }
        let Some(bytes) = self.reads.borrow_mut().pop_front() else {
            return Ok(0);
        };
        out[..bytes.len()].copy_from_slice(&bytes);
        Ok(bytes.len())
    }
}

#[derive(Default)]
struct Callbacks {
    trace: Vec<u8>,
    collected: VecDeque<u8>,
    exit: bool,
    exit_on_commit: bool,
    exit_on_collect: bool,
    exit_on_byte: bool,
    fail_commit: bool,
    timeout_multiplier: u32,
    recorded: Vec<u8>,
    frame_on: Option<u8>,
    pending_frame: Cell<bool>,
}

impl EventLoopCallbacks for Callbacks {
    type Error = TestError;

    fn collect_facts(&mut self) -> Result<(), Self::Error> {
        self.trace.push(b't');
        self.exit |= self.exit_on_collect;
        Ok(())
    }

    fn next_collected_byte(&mut self) -> Option<u8> {
        self.collected.pop_front()
    }

    fn handle_byte(&mut self, byte: u8) -> Result<(), Self::Error> {
        self.trace.push(byte);
        if self.frame_on == Some(byte) {
            self.pending_frame.set(true);
        }
        self.exit |= self.exit_on_byte;
        Ok(())
    }

    fn settle_delivery_epoch(&mut self) -> Result<(), Self::Error> {
        self.trace.push(b's');
        Ok(())
    }

    fn commit_frame(&mut self) -> Result<(), Self::Error> {
        self.trace.push(b'c');
        self.exit |= self.exit_on_commit;
        if self.fail_commit {
            return Err(TestError::FinalCommit);
        }
        Ok(())
    }

    fn exit_requested(&self) -> bool {
        self.exit
    }

    fn record_input(&mut self, bytes: &[u8]) {
        self.recorded.extend_from_slice(bytes);
    }

    fn pause_input_for_frame(&self) -> bool {
        self.pending_frame.replace(false)
    }

    fn poll_timeout(&mut self, default: PollTimeout) -> PollTimeout {
        match default {
            PollTimeout::Until(duration) if self.timeout_multiplier > 0 => {
                PollTimeout::Until(duration.saturating_mul(self.timeout_multiplier))
            }
            other => other,
        }
    }
}

fn event_loop(terminal: &dyn TerminalInput) -> EventLoop<'_> {
    static TRACER: OnceLock<Tracer> = OnceLock::new();
    EventLoop::new(terminal, TRACER.get_or_init(Tracer::disabled))
}

#[test]
fn input_from_one_ready_burst_is_settled_and_committed_once() {
    let terminal = Terminal::open(&[b"ab", b"de"]);
    let mut callbacks = Callbacks::default();

    assert_eq!(event_loop(&terminal).pump_ready_input(&mut callbacks), Ok(None));

    assert_eq!(callbacks.trace, b"abdesc");
    assert_eq!(callbacks.recorded, b"abde");
}

#[test]
fn a_frame_boundary_keeps_buffered_input_in_order_across_reads() {
    let terminal = Terminal::open(&[b"ab", b"de"]);
    let mut callbacks = Callbacks {
        frame_on: Some(b'a'),
        ..Callbacks::default()
    };

    assert_eq!(event_loop(&terminal).pump_ready_input(&mut callbacks), Ok(None));
    assert_eq!(callbacks.trace, b"acbdesc");
    assert_eq!(callbacks.recorded, b"abde");
}

#[test]
fn an_idle_cooperative_pump_does_nothing() {
    let terminal = Terminal::open(&[]);
    let mut callbacks = Callbacks::default();

    assert_eq!(event_loop(&terminal).pump_ready_input(&mut callbacks), Ok(None));
    assert!(callbacks.trace.is_empty());
}

#[test]
fn a_facts_only_delivery_epoch_is_settled_before_commit() {
    let terminal = Terminal::open(&[]);
    let mut callbacks = Callbacks {
        exit_on_commit: true,
        ..Callbacks::default()
    };

    assert_eq!(
        event_loop(&terminal).run(PollTimeout::Immediate, &mut callbacks),
        Ok(ExitCause::RequestedExit)
    );
    assert_eq!(callbacks.trace, b"tsc");
}

#[test]
fn facts_and_probe_collected_input_precede_polled_input() {
    let terminal = Terminal::closing(&[b"ab"]);
    let mut callbacks = Callbacks {
        collected: VecDeque::from(*b"x"),
        ..Callbacks::default()
    };

    assert_eq!(
        event_loop(&terminal).run(PollTimeout::Until(Duration::from_millis(8)), &mut callbacks),
        Ok(ExitCause::InputClosed)
    );
    assert_eq!(callbacks.trace, b"txabc");
}

#[test]
fn a_dynamic_timeout_is_used_for_the_blocking_poll() {
    let terminal = Terminal::closing(&[]);
    let mut callbacks = Callbacks {
        timeout_multiplier: 2,
        ..Callbacks::default()
    };

    assert_eq!(
        event_loop(&terminal).run(PollTimeout::Until(Duration::from_millis(8)), &mut callbacks),
        Ok(ExitCause::InputClosed)
    );
    assert_eq!(
        terminal.timeouts.borrow().first().copied(),
        Some(PollTimeout::Until(Duration::from_millis(16)))
    );
}

#[test]
fn an_exit_requested_during_fact_collection_skips_poll_and_commit() {
    let terminal = Terminal::open(&[]);
    let mut callbacks = Callbacks {
        exit_on_collect: true,
        ..Callbacks::default()
    };

    assert_eq!(
        event_loop(&terminal).run(PollTimeout::Immediate, &mut callbacks),
        Ok(ExitCause::RequestedExit)
    );
    assert_eq!(terminal.polls.get(), 0);
    assert_eq!(callbacks.trace, b"t");
}

#[test]
fn an_exit_requested_by_input_skips_settlement_and_commit() {
    let terminal = Terminal::open(&[b"ab"]);
    let mut callbacks = Callbacks {
        exit_on_byte: true,
        ..Callbacks::default()
    };

    assert_eq!(
        event_loop(&terminal).run(PollTimeout::Immediate, &mut callbacks),
        Ok(ExitCause::RequestedExit)
    );
    assert_eq!(callbacks.trace, b"ta");
}

#[test]
fn a_failed_final_commit_after_hangup_is_a_clean_close() {
    let terminal = Terminal::closing(&[b"ab"]);
    let mut callbacks = Callbacks {
        fail_commit: true,
        ..Callbacks::default()
    };

    assert_eq!(
        event_loop(&terminal).run(PollTimeout::Immediate, &mut callbacks),
        Ok(ExitCause::InputClosed)
    );
    assert_eq!(callbacks.trace, b"tabc");
}

#[test]
fn eof_and_hangup_both_close_without_requesting_application_exit() {
    for terminal in [Terminal::open(&[b""]), Terminal::closing(&[])] {
        let mut callbacks = Callbacks::default();

        assert_eq!(
            event_loop(&terminal).run(PollTimeout::Immediate, &mut callbacks),
            Ok(ExitCause::InputClosed)
        );
        assert!(!callbacks.exit);
    }
}

#[test]
fn sustained_readability_cannot_starve_a_frame_commit() {
    let terminal = Terminal::always_readable();
    let mut callbacks = Callbacks {
        exit_on_commit: true,
        ..Callbacks::default()
    };

    assert_eq!(
        event_loop(&terminal).run(PollTimeout::Immediate, &mut callbacks),
        Ok(ExitCause::RequestedExit)
    );
    assert_eq!(
        callbacks.trace.iter().filter(|&&byte| byte == b'x').count(),
        MAX_INPUT_READS_PER_FACT_COLLECTION
    );
    assert_eq!(callbacks.trace.last(), Some(&b'c'));
}

#[test]
fn handled_input_is_committed_before_read_eof() {
    let terminal = Terminal::open(&[b"x", b""]);
    let mut callbacks = Callbacks {
        fail_commit: true,
        ..Callbacks::default()
    };

    assert_eq!(
        event_loop(&terminal).run(PollTimeout::Immediate, &mut callbacks),
        Ok(ExitCause::InputClosed)
    );
    assert_eq!(callbacks.trace, b"txc");
}

#[test]
fn eof_after_ready_input_remains_input_closed_when_final_commit_requests_exit() {
    let terminal = Terminal::open(&[b"x", b""]);
    let mut callbacks = Callbacks {
        exit_on_commit: true,
        ..Callbacks::default()
    };

    assert_eq!(
        event_loop(&terminal).pump_ready_input(&mut callbacks),
        Ok(Some(ExitCause::InputClosed))
    );
    assert_eq!(callbacks.trace, b"xc");
}

#[test]
fn a_readable_hangup_with_input_requested_exit_keeps_requested_exit() {
    struct ReadableAndHungUp {
        pending: Cell<bool>,
    }

    impl TerminalInput for ReadableAndHungUp {
        fn poll_input(&self, _: PollTimeout) -> Result<TerminalPoll, TerminalInputError> {
            Ok(TerminalPoll::new(self.pending.get(), true, false))
        }

        fn read(&self, out: &mut [u8]) -> Result<usize, TerminalInputError> {
            if self.pending.replace(false) {
                out[0] = b'x';
                Ok(1)
            } else {
                Ok(0)
            }
        }
    }

    let terminal = ReadableAndHungUp {
        pending: Cell::new(true),
    };
    let mut callbacks = Callbacks {
        exit_on_byte: true,
        ..Callbacks::default()
    };

    assert_eq!(
        event_loop(&terminal).pump_ready_input(&mut callbacks),
        Ok(Some(ExitCause::RequestedExit))
    );
    assert_eq!(callbacks.trace, b"x");
}

#[test]
fn callback_errors_are_not_reclassified_as_input_closure() {
    struct FailingCallbacks;

    impl EventLoopCallbacks for FailingCallbacks {
        type Error = TestError;

        fn collect_facts(&mut self) -> Result<(), Self::Error> {
            Err(TestError::Unexpected)
        }
        fn next_collected_byte(&mut self) -> Option<u8> {
            None
        }
        fn handle_byte(&mut self, _: u8) -> Result<(), Self::Error> {
            Ok(())
        }
        fn settle_delivery_epoch(&mut self) -> Result<(), Self::Error> {
            Ok(())
        }
        fn commit_frame(&mut self) -> Result<(), Self::Error> {
            Ok(())
        }
        fn exit_requested(&self) -> bool {
            false
        }
        fn record_input(&mut self, _: &[u8]) {}
    }

    let terminal = Terminal::open(&[]);
    assert!(matches!(
        event_loop(&terminal).run(PollTimeout::Immediate, &mut FailingCallbacks),
        Err(TestError::Unexpected)
    ));
}
