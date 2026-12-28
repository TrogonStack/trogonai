use std::cell::{Cell, RefCell};
use std::rc::Rc;

use futures_executor::block_on;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::{ToolAnswer, ToolRequest};
use trogonai_harness_types::hash::ContentHash;

use super::*;

/// What each call did, in the order it happened.
type Seen = Rc<RefCell<Vec<String>>>;

fn finished(ordinal: u32, lane: Lane) -> Finished {
    Finished {
        deferred: None,
        ordinal,
        request: ContentHash::of(b"request"),
        call: ToolRequest::new("tools.any", "{}"),
        lane,
        answer: ToolAnswer::Value("null".to_owned()).into(),
    }
}

/// What a call waits for until a test opens it.
type Gate = Rc<Cell<bool>>;

async fn passing(gate: Gate) {
    poll_fn(|task| {
        if gate.get() {
            return Poll::Ready(());
        }
        task.waker().wake_by_ref();
        Poll::Pending
    })
    .await;
}

/// A call that says when it begins and ends, and between them waits for `gate`.
fn call(seen: &Seen, ordinal: u32, lane: Lane, gate: Option<Gate>) -> RunningCall<'static> {
    let seen = Rc::clone(seen);
    Box::pin(async move {
        seen.borrow_mut().push(format!("begin {ordinal}"));
        if let Some(gate) = gate {
            passing(gate).await;
        }
        seen.borrow_mut().push(format!("end {ordinal}"));
        finished(ordinal, lane)
    })
}

#[test]
fn reads_overlap_and_a_change_waits_for_the_ones_before_it_and_holds_the_ones_after() {
    let seen = Seen::default();
    let mut open = OpenCalls::default();
    let gate = Gate::default();
    open.open(Lane::Read, call(&seen, 0, Lane::Read, Some(Rc::clone(&gate))));
    open.open(Lane::Read, call(&seen, 1, Lane::Read, None));
    open.open(Lane::Change, call(&seen, 2, Lane::Change, None));
    open.open(Lane::Read, call(&seen, 3, Lane::Read, None));
    open.open(Lane::Change, call(&seen, 4, Lane::Change, None));

    block_on(async {
        assert_eq!(open.next().await.expect("a call").ordinal, 1);
        assert_eq!(
            *seen.borrow(),
            ["begin 0", "begin 1", "end 1"],
            "the change waits for the slow read"
        );
        gate.set(true);
        while open.next().await.is_some() {}
    });
    assert_eq!(
        seen.borrow()[3..],
        ["end 0", "begin 2", "end 2", "begin 3", "end 3", "begin 4", "end 4"]
    );
}

#[test]
fn a_call_that_touches_no_file_waits_for_nothing() {
    let seen = Seen::default();
    let mut open = OpenCalls::default();
    let gate = Gate::default();
    open.open(Lane::Change, call(&seen, 0, Lane::Change, Some(Rc::clone(&gate))));
    open.open(Lane::Free, call(&seen, 1, Lane::Free, None));
    assert_eq!(block_on(open.next()).expect("a call").ordinal, 1);
}

#[test]
fn a_call_waited_for_by_name_keeps_the_ones_that_finish_first() {
    let seen = Seen::default();
    let mut open = OpenCalls::default();
    open.open(Lane::Free, call(&seen, 0, Lane::Free, None));
    open.open(Lane::Change, call(&seen, 1, Lane::Change, None));
    open.open(Lane::Read, call(&seen, 2, Lane::Read, None));
    block_on(async {
        assert_eq!(open.finish(2).await.expect("the read").ordinal, 2);
        let mut kept = vec![
            open.next().await.expect("a kept call").ordinal,
            open.next().await.expect("a kept call").ordinal,
        ];
        kept.sort_unstable();
        assert_eq!(kept, [0, 1]);
        assert!(open.next().await.is_none());
    });
}

/// Opens a change that waits for a gate, a read and a change behind it, and a
/// free call that ends at once, and runs them until that one has.
fn a_program_that_stopped_waiting(seen: &Seen) -> (OpenCalls<'static>, Gate) {
    let mut open = OpenCalls::default();
    let gate = Gate::default();
    open.open(Lane::Change, call(seen, 0, Lane::Change, Some(Rc::clone(&gate))));
    open.open(Lane::Read, call(seen, 1, Lane::Read, None));
    open.open(Lane::Change, call(seen, 2, Lane::Change, None));
    open.open(Lane::Free, call(seen, 3, Lane::Free, None));
    assert_eq!(block_on(open.next()).expect("the free call").ordinal, 3);
    (open, gate)
}

#[test]
fn a_change_already_begun_is_seen_through_when_the_program_stops_waiting() {
    let seen = Seen::default();
    let (open, gate) = a_program_that_stopped_waiting(&seen);
    gate.set(true);
    let abandoned = block_on(open.abandon(|| true));
    assert_eq!((abandoned.calls, abandoned.changes), (3, 1));
    assert_eq!(
        *seen.borrow(),
        ["begin 0", "begin 3", "end 3", "end 0"],
        "nothing behind it began"
    );
}

#[test]
fn a_change_still_being_asked_about_is_dropped_with_the_rest() {
    let seen = Seen::default();
    let (open, _gate) = a_program_that_stopped_waiting(&seen);
    let abandoned = block_on(open.abandon(|| false));
    assert_eq!((abandoned.calls, abandoned.changes), (3, 2));
    assert!(!seen.borrow().contains(&"end 0".to_owned()));
}

/// A call that takes `takes` on `clock`.
fn taking(clock: &FixedClock, ordinal: u32, lane: Lane, takes: Duration) -> RunningCall<'static> {
    let clock = clock.clone();
    Box::pin(async move {
        clock.advance(takes);
        finished(ordinal, lane)
    })
}

#[test]
fn only_time_waited_on_nothing_but_a_command_is_kept_apart() {
    const SECOND: Duration = Duration::from_secs(1);
    let clock = FixedClock::new();
    let mut open = OpenCalls::timed_by(&clock);
    for (ordinal, lane) in [
        (0, Lane::Read),
        (1, Lane::Change),
        (2, Lane::Command),
        (3, Lane::Command),
    ] {
        open.open(lane, taking(&clock, ordinal, lane, SECOND));
    }
    let mut waited = Vec::new();
    block_on(async {
        while let Some(done) = open.next().await {
            waited.push((done.ordinal, open.take_command_time()));
        }
    });
    assert_eq!(
        waited,
        [(0, Duration::ZERO), (1, Duration::ZERO), (2, SECOND), (3, SECOND)]
    );

    // A call that runs beside a command would have been waited on anyway.
    let gate = Gate::default();
    let seen = Seen::default();
    open.open(Lane::Command, taking(&clock, 4, Lane::Command, SECOND));
    open.open(Lane::Free, call(&seen, 5, Lane::Free, Some(Rc::clone(&gate))));
    assert_eq!(block_on(open.next()).expect("the command").ordinal, 4);
    assert_eq!(open.take_command_time(), Duration::ZERO);
    gate.set(true);
}

#[test]
fn commands_run_one_at_a_time_and_are_counted_apart_from_changes() {
    let seen = Seen::default();
    let gate = Gate::default();
    let mut open = OpenCalls::default();
    open.open(Lane::Command, call(&seen, 0, Lane::Command, Some(Rc::clone(&gate))));
    open.open(Lane::Command, call(&seen, 1, Lane::Command, None));
    open.open(Lane::Change, call(&seen, 2, Lane::Change, None));
    open.open(Lane::Free, call(&seen, 3, Lane::Free, None));
    assert_eq!(block_on(open.next()).expect("the free call").ordinal, 3);
    assert_eq!(*seen.borrow(), ["begin 0", "begin 3", "end 3"]);
    let abandoned = block_on(open.abandon(|| false));
    assert_eq!(
        (abandoned.calls, abandoned.changes, abandoned.commands),
        (3, 1, 2),
        "one was still being asked about"
    );
}
