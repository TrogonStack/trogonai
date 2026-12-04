use super::*;

#[test]
fn a_token_cancels_every_copy_of_itself() {
    let token = CancelToken::new();
    let held_elsewhere = token.clone();

    assert!(!held_elsewhere.is_cancelled());
    token.cancel();
    assert!(
        held_elsewhere.is_cancelled(),
        "the two ends have to be the same flag or nobody is listening"
    );
}

#[test]
fn an_operation_nobody_can_cancel_is_a_token_nobody_kept() {
    assert!(!CancelToken::new().is_cancelled());
}

#[test]
fn a_token_from_an_existing_flag_reads_that_same_flag() {
    let flag = Arc::new(AtomicBool::new(false));
    let token = CancelToken::from_flag(Arc::clone(&flag));

    flag.store(true, Ordering::Release);

    assert!(
        token.is_cancelled(),
        "the token has to be the caller's flag, not a copy of it"
    );
}

#[test]
fn cancellation_wakes_every_waiting_copy() {
    let token = CancelToken::new();
    let first = token.clone();
    let second = token.clone();
    let first_waiter = std::thread::spawn(move || futures_executor::block_on(first.cancelled()));
    let second_waiter = std::thread::spawn(move || futures_executor::block_on(second.cancelled()));

    token.cancel();

    first_waiter.join().expect("first waiter");
    second_waiter.join().expect("second waiter");
}
