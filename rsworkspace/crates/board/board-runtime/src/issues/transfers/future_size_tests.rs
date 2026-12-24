
use super::*;
use std::future::Future;

struct Callers;

impl BoardCallers for Callers {
    async fn caller(&self, _: &str) -> Result<Option<crate::caller::Caller>> {
        Ok(None)
    }
}

fn apply_transfer_size<'a, F: Future + 'a>(_: impl FnOnce(&'a Store, &'a Callers, TransferRequest<'a>) -> F) -> usize {
    std::mem::size_of::<F>()
}

fn resume_lock_size<'a, F: Future + 'a>(
    _: impl FnOnce(&'a Store, &'a Store, &'a Store, &'a Callers, &'a TransferLock) -> F,
) -> usize {
    std::mem::size_of::<F>()
}

fn ensure_decision_size<'a, F: Future + 'a>(
    _: impl FnOnce(&'a Store, &'a Store, &'a Store, &'a Callers, &'a TransferLock) -> F,
) -> usize {
    std::mem::size_of::<F>()
}

fn finish_accepted_size<'a, F: Future + 'a>(
    _: impl FnOnce(&'a Store, &'a Store, &'a Store, &'a TransferLock, &'a TransferArrival) -> F,
) -> usize {
    std::mem::size_of::<F>()
}

fn finish_rejected_size<'a, F: Future + 'a>(_: impl FnOnce(&'a Store, &'a Store, &'a TransferRejection) -> F) -> usize {
    std::mem::size_of::<F>()
}

#[test]
fn transfer_futures_stay_below_the_large_future_threshold() {
    const LIMIT: usize = 11 * 1024;
    let sizes = [
        (
            "apply_transfer",
            apply_transfer_size(|store, callers, request| store.apply_transfer(callers, request)),
        ),
        (
            "resume_lock",
            resume_lock_size(|store, source, target, callers, lock| store.resume_lock(source, target, callers, lock)),
        ),
        (
            "ensure_destination_decision",
            ensure_decision_size(|store, source, target, callers, lock| {
                store.ensure_destination_decision(source, target, callers, lock)
            }),
        ),
        (
            "finish_accepted",
            finish_accepted_size(|store, source, target, lock, arrival| {
                store.finish_accepted(source, target, lock, arrival)
            }),
        ),
        (
            "finish_rejected",
            finish_rejected_size(|store, source, rejection| store.finish_rejected(source, rejection)),
        ),
    ];
    for (name, bytes) in sizes {
        assert!(bytes < LIMIT, "{name} future is {bytes} bytes");
    }
}
