use std::cell::Cell;

use super::{BuildCheckpoint, BuildCheckpointError, WORK_QUOTA, consume, poll, tick};

#[test]
fn checkpoint_polls_only_when_its_quota_is_exhausted() {
    let polls = Cell::new(0);
    let mut checkpoint = BuildCheckpoint::init(|| {
        polls.set(polls.get() + 1);
        false
    });
    consume(Some(&mut checkpoint), WORK_QUOTA - 1).expect("under quota");
    assert_eq!(polls.get(), 0);
    tick(Some(&mut checkpoint)).expect("quota boundary");
    assert_eq!(polls.get(), 1);
    consume(Some(&mut checkpoint), WORK_QUOTA * 2 + 7).expect("multi-quota work");
    assert_eq!(polls.get(), 2);
    consume(Some(&mut checkpoint), WORK_QUOTA - 8).expect("remaining quota");
    assert_eq!(polls.get(), 2);
    tick(Some(&mut checkpoint)).expect("next quota boundary");
    assert_eq!(polls.get(), 3);
    consume::<fn() -> bool>(None, WORK_QUOTA).expect("optional checkpoint");
}

#[test]
fn checkpoint_returns_pending_after_updating_quota() {
    let polls = Cell::new(0);
    let mut checkpoint = BuildCheckpoint::init(|| {
        polls.set(polls.get() + 1);
        true
    });
    let error = consume(Some(&mut checkpoint), WORK_QUOTA).expect_err("pending input");
    assert_eq!(error, BuildCheckpointError::InputPending);
    assert_eq!(polls.get(), 1);
    consume(Some(&mut checkpoint), WORK_QUOTA - 1).expect("updated quota");
    assert_eq!(polls.get(), 1);
    assert_eq!(tick(Some(&mut checkpoint)), Err(BuildCheckpointError::InputPending));
    assert_eq!(polls.get(), 2);
}

#[test]
fn checkpoint_preserves_multi_quota_modulo_remainder() {
    let polls = Cell::new(0);
    let mut checkpoint = BuildCheckpoint::init(|| {
        polls.set(polls.get() + 1);
        false
    });
    consume(Some(&mut checkpoint), WORK_QUOTA * 3 + 11).expect("multi-quota work");
    assert_eq!(polls.get(), 1);
    consume(Some(&mut checkpoint), WORK_QUOTA - 12).expect("remaining modulo quota");
    assert_eq!(polls.get(), 1);
    consume(Some(&mut checkpoint), 1).expect("quota boundary");
    assert_eq!(polls.get(), 2);
}

#[test]
fn optional_checkpoint_operations_are_no_ops() {
    assert_eq!(tick::<fn() -> bool>(None), Ok(()));
    assert_eq!(consume::<fn() -> bool>(None, 0), Ok(()));
    assert_eq!(poll::<fn() -> bool>(None), Ok(()));
}
