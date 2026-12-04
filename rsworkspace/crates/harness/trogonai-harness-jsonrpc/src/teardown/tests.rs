use std::task::Poll;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedChild};
use trogonai_harness_host::process::Command;
use trogonai_harness_host::{ChildOutput, Clock, ProcessAttach};

use super::*;
use crate::frame::NewlineFraming;

#[test]
fn a_child_whose_output_ended_is_closed_and_reaped_without_being_terminated() {
    let child = ScriptedChild::new().saying("bye\n");
    let timer = FixedTimer::on(FixedClock::new());
    let seams = Seams {
        clock: timer.clock(),
        timer: &timer,
    };
    let attached = block_on(child.attach(Command::new("server"))).unwrap();
    let mut process = attached.process;
    let mut frames = FrameReader::new(attached.output, NewlineFraming::new());

    block_on(close_child(
        process.as_mut(),
        &mut frames,
        seams,
        Shutdown::Graceful(Duration::from_secs(1)),
    ));

    assert!(child.input_closed());
    assert!(!child.terminated());
    assert!(child.reaped());
}

#[test]
fn a_forced_shutdown_terminates_a_child_that_is_still_talking() {
    let child = ScriptedChild::new().saying("still here\n");
    let timer = FixedTimer::on(FixedClock::new());
    let seams = Seams {
        clock: timer.clock(),
        timer: &timer,
    };
    let attached = block_on(child.attach(Command::new("server"))).unwrap();
    let mut process = attached.process;
    let mut frames = FrameReader::new(attached.output, NewlineFraming::new());

    block_on(close_child(process.as_mut(), &mut frames, seams, Shutdown::Forced));

    assert!(child.input_closed());
    assert!(child.terminated());
    assert!(child.reaped());
}

/// Output that sends `chunk` forever, handing control back between sends
/// the way a real pipe does, so a window racing it still gets its turn.
fn talking_forever(chunk: &'static [u8]) -> ChildOutput {
    let mut yield_next = false;
    Box::pin(futures_util::stream::poll_fn(move |context| {
        yield_next = !yield_next;
        if yield_next {
            context.waker().wake_by_ref();
            return Poll::Pending;
        }
        Poll::Ready(Some(Ok(chunk.to_vec().into())))
    }))
}

#[test]
fn a_graceful_shutdown_terminates_a_child_still_talking_when_its_window_runs_out() {
    let child = ScriptedChild::new();
    let timer = FixedTimer::on(FixedClock::new());
    let seams = Seams {
        clock: timer.clock(),
        timer: &timer,
    };
    let attached = block_on(child.attach(Command::new("server"))).unwrap();
    let mut process = attached.process;
    let mut frames = FrameReader::new(talking_forever(b"chatter\n"), NewlineFraming::new());
    let grace = Duration::from_millis(50);

    block_on(close_child(
        process.as_mut(),
        &mut frames,
        seams,
        Shutdown::Graceful(grace),
    ));

    assert!(timer.clock().elapsed() >= grace);
    assert!(!frames.ended());
    assert!(child.input_closed());
    assert!(child.terminated());
    assert!(child.reaped());
}

#[test]
fn an_immediate_shutdown_waits_out_its_window_without_reading_then_terminates() {
    let child = ScriptedChild::new().saying("still here\n");
    let timer = FixedTimer::on(FixedClock::new());
    let seams = Seams {
        clock: timer.clock(),
        timer: &timer,
    };
    let attached = block_on(child.attach(Command::new("server"))).unwrap();
    let mut process = attached.process;
    let mut frames = FrameReader::new(attached.output, NewlineFraming::new());
    let window = Duration::from_millis(20);

    block_on(close_child(
        process.as_mut(),
        &mut frames,
        seams,
        Shutdown::Immediate(window),
    ));

    assert!(timer.clock().elapsed() >= window);
    assert!(!frames.ended(), "an immediate shutdown never reads the output");
    assert!(child.input_closed());
    assert!(child.terminated());
    assert!(child.reaped());
}
