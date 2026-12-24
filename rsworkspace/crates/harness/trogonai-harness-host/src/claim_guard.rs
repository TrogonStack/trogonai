//! Retains live operations while their actual worker authority is uncertain.

use std::future::Future;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use crate::CancelToken;
use crate::clock::{Clock, Timer};
use crate::handoff::{ClaimAccess, HandoffError};
use crate::journal::JournalStoreError;
use futures_util::StreamExt as _;
use futures_util::future::{Either, select};
use futures_util::stream::FuturesUnordered;
use trogonai_harness_types::UnixMillis;

use crate::handoff::{HandoffStore, WorkerClaim};

/// Host-owned wait context for one claimed operation.
#[derive(Clone)]
pub struct ClaimWait {
    /// Original host clock for the claim and operation.
    pub clock: Arc<dyn Clock>,
    /// Original host timer for bounded authority waits.
    pub timer: Arc<dyn Timer>,
    /// Actual cancellation token for the admitted session or invocation.
    pub cancel: CancelToken,
}

/// Why a retained operation can no longer publish.
#[derive(Debug, thiserror::Error)]
pub enum GuardError {
    /// The actual owner requested cancellation.
    #[error("worker execution cancelled")]
    Cancelled,
    /// The backend confirmed a terminal refusal or unsupported capability.
    #[error(transparent)]
    Authority(#[from] HandoffError),
}

enum Step<T> {
    Confirm,
    Completed(T),
}

fn transient(error: &HandoffError) -> bool {
    matches!(error, HandoffError::Storage(JournalStoreError::Unavailable))
}

/// Polls `future` only when something it waits for wakes it, however often a caller
/// with other work beside it polls this.
///
/// A claimed operation checks its authority on every poll, and a durable store syncs
/// for every check under its journal lock. Polls that a sibling's timer causes would
/// keep that lock from the journal writes the operation itself is waiting for.
pub async fn on_own_wake<F: Future>(future: F) -> F::Output {
    FuturesUnordered::from_iter([future]).select_next_some().await
}

/// Owns a pending future or its exact Ready payload until current authority is confirmed.
///
/// Only authority confirmation repeats on typed storage uncertainty. The operation
/// itself is never polled while unconfirmed, and a captured Ready is never repolled.
///
/// # Errors
/// Returns cancellation or actual terminal authority refusal without authorizing replay.
pub async fn retain_current<F: Future>(
    store: &dyn HandoffStore,
    claim: &WorkerClaim,
    wait: &ClaimWait,
    future: F,
) -> Result<F::Output, GuardError> {
    let mut future = std::pin::pin!(future);
    let mut completed = None;
    let execution = async {
        loop {
            let step = std::future::poll_fn(|context| {
                match store.check(claim) {
                    Ok(()) => {}
                    Err(error) if transient(&error) => return Poll::Ready(Ok(Step::Confirm)),
                    Err(error) => return Poll::Ready(Err(error)),
                }
                if completed.is_none()
                    && let Poll::Ready(value) = future.as_mut().poll(context)
                {
                    completed = Some(value);
                }
                match store.check(claim) {
                    Ok(()) => match completed.take() {
                        Some(value) => Poll::Ready(Ok(Step::Completed(value))),
                        None => Poll::Pending,
                    },
                    Err(error) if transient(&error) => Poll::Ready(Ok(Step::Confirm)),
                    Err(error) => Poll::Ready(Err(error)),
                }
            })
            .await?;
            match step {
                Step::Completed(value) => return Ok(value),
                Step::Confirm => match store.confirm_claim(claim, ClaimAccess::Execution).await {
                    Ok(()) => {}
                    Err(error) if transient(&error) => {
                        wait.timer.sleep(Duration::from_millis(1)).await;
                    }
                    Err(error) => return Err(GuardError::Authority(error)),
                },
            }
        }
    };
    let deadline = async {
        loop {
            let now = UnixMillis::from_system_time(wait.clock.now()).unwrap_or(UnixMillis::new(i64::MAX));
            let remaining = claim.deadline().as_millis().saturating_sub(now.as_millis());
            if remaining <= 0 {
                return GuardError::Authority(HandoffError::Deadline);
            }
            wait.timer.sleep(Duration::from_millis(remaining as u64)).await;
        }
    };
    let revocation = async {
        loop {
            store.revoked(claim).await;
            match store.check(claim) {
                Ok(()) => wait.timer.sleep(Duration::from_millis(1)).await,
                Err(error) if transient(&error) => match store.confirm_claim(claim, ClaimAccess::Execution).await {
                    Ok(()) => {}
                    Err(error) if transient(&error) => wait.timer.sleep(Duration::from_millis(1)).await,
                    Err(error) => return GuardError::Authority(error),
                },
                Err(error) => return GuardError::Authority(error),
            }
        }
    };
    let stop = async {
        let terminal = async {
            match select(Box::pin(deadline), Box::pin(revocation)).await {
                Either::Left((error, _)) | Either::Right((error, _)) => error,
            }
        };
        match select(Box::pin(wait.cancel.cancelled()), Box::pin(terminal)).await {
            Either::Left(_) => GuardError::Cancelled,
            Either::Right((error, _)) => error,
        }
    };
    match select(Box::pin(stop), Box::pin(on_own_wake(execution))).await {
        Either::Left((error, _)) => Err(error),
        Either::Right((result, _)) => result,
    }
}

#[cfg(test)]
mod tests;
