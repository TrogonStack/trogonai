use std::sync::atomic::{AtomicUsize, Ordering};

use futures_executor::block_on;
use futures_util::future::{pending, ready};

use super::*;
use std::time::Duration;

struct Nudging {
    cancel: CancelToken,
    looks: AtomicUsize,
    looks_before_cancelling: usize,
}

impl Nudging {
    fn after(looks_before_cancelling: usize, cancel: &CancelToken) -> Self {
        Self {
            cancel: cancel.clone(),
            looks: AtomicUsize::new(0),
            looks_before_cancelling,
        }
    }

    fn looks(&self) -> usize {
        self.looks.load(Ordering::Acquire)
    }
}

#[async_trait::async_trait]
impl Timer for Nudging {
    async fn sleep(&self, _duration: Duration) {
        if self.looks.fetch_add(1, Ordering::AcqRel) + 1 >= self.looks_before_cancelling {
            self.cancel.cancel();
        }
    }
}

#[test]
fn a_request_that_answers_first_is_the_answer() {
    let cancel = CancelToken::new();

    let answered = block_on(run_bounded(&cancel, pending(), pending(), ready(7)));

    assert_eq!(answered, Ok(7));
}

#[test]
fn a_request_nobody_wanted_is_refused_before_it_is_made() {
    let cancel = CancelToken::new();
    cancel.cancel();

    let answered = block_on(run_bounded(&cancel, pending(), pending(), async {
        unreachable!("a cancelled request is never made")
    }));

    assert_eq!(answered, Err(BoundedFailureError::Cancelled));
}

#[test]
fn a_cancellation_that_arrives_first_ends_the_request() {
    let cancel = CancelToken::new();

    let answered: Result<u8, _> = block_on(run_bounded(&cancel, ready(()), pending(), pending()));

    assert_eq!(answered, Err(BoundedFailureError::Cancelled));
}

#[test]
fn a_window_that_closes_first_ends_the_request() {
    let cancel = CancelToken::new();

    let answered: Result<u8, _> = block_on(run_bounded(&cancel, pending(), ready(()), pending()));

    assert_eq!(answered, Err(BoundedFailureError::TimedOut));
}

#[test]
fn an_answer_that_arrived_as_it_was_cancelled_is_still_a_cancellation() {
    let cancel = CancelToken::new();
    let cancelling = async {
        cancel.cancel();
        7
    };

    let answered = block_on(run_bounded(&cancel, pending(), pending(), cancelling));

    assert_eq!(answered, Err(BoundedFailureError::Cancelled));
}

#[test]
fn a_window_that_closed_after_a_cancellation_reports_the_cancellation() {
    let cancel = CancelToken::new();
    let closing = async { cancel.cancel() };

    let answered: Result<u8, _> = block_on(run_bounded(&cancel, pending(), closing, pending()));

    assert_eq!(answered, Err(BoundedFailureError::Cancelled));
}

#[test]
fn the_race_is_decided_before_the_request_is_polled() {
    let cancel = CancelToken::new();

    let answered: Result<u8, _> = block_on(run_bounded(&cancel, pending(), ready(()), async {
        unreachable!("the window had already closed")
    }));

    assert_eq!(answered, Err(BoundedFailureError::TimedOut));
}

#[test]
fn a_flag_nobody_can_wake_on_is_looked_at_until_it_flips() {
    let cancel = CancelToken::new();
    let timer = Nudging::after(3, &cancel);

    block_on(cancellation(&cancel, &timer));

    assert_eq!(timer.looks(), 3);
    assert!(cancel.is_cancelled());
}

#[test]
fn a_flag_already_set_is_not_waited_on_at_all() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let timer = Nudging::after(1, &cancel);

    block_on(cancellation(&cancel, &timer));

    assert_eq!(timer.looks(), 0);
}
