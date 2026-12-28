//! Deterministic ordering checks for [`super::TeamBinding::supervise`].
//! Construct synthetic owners with Tokio only; no broker or JetStream.

use std::future;

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{TeamBinding, TeamBindingError};

fn binding(
    ended: CancellationToken,
    stop: CancellationToken,
    task: tokio::task::JoinHandle<Result<(), TeamBindingError>>,
) -> TeamBinding {
    TeamBinding {
        stop: stop.drop_guard(),
        ended,
        task,
    }
}

#[tokio::test]
async fn supervise_drops_pending_worker_while_teardown_is_blocked() {
    let ended = CancellationToken::new();
    let (release_teardown, blocked) = oneshot::channel::<()>();
    let dropped = CancellationToken::new();
    let task = tokio::spawn(async move {
        blocked.await.unwrap();
        Err(TeamBindingError::Assignment)
    });
    let supervised = binding(ended.clone(), CancellationToken::new(), task).supervise(async {
        let _hold = dropped.clone().drop_guard();
        future::pending::<()>().await;
    });
    tokio::pin!(supervised);
    assert!(futures_util::poll!(&mut supervised).is_pending());
    assert!(!dropped.is_cancelled());
    ended.cancel();
    assert!(futures_util::poll!(&mut supervised).is_pending());
    assert!(dropped.is_cancelled(), "worker must drop before teardown finishes");

    release_teardown.send(()).unwrap();
    let closed = supervised.await;
    assert!(matches!(closed, Err(TeamBindingError::Assignment)));
}

#[tokio::test]
async fn supervise_ended_and_ready_worker_never_polls_worker() {
    let ended = CancellationToken::new();
    ended.cancel();
    let closed = binding(ended, CancellationToken::new(), tokio::spawn(async { Ok(()) }))
        .supervise(async { panic!("worker polled after withdrawal") })
        .await;
    assert!(matches!(closed, Err(TeamBindingError::Assignment)));
}

#[tokio::test]
async fn supervise_teardown_error_dominates_worker_success() {
    let ended = CancellationToken::new();
    let stop = CancellationToken::new();
    let owner = stop.clone();
    let task = tokio::spawn(async move {
        owner.cancelled().await;
        Err(TeamBindingError::Teardown)
    });
    let closed = binding(ended, stop, task).supervise(async { "worker-ok" }).await;
    assert!(matches!(closed, Err(TeamBindingError::Teardown)));
}

#[tokio::test]
async fn supervise_owner_panic_maps_to_teardown() {
    let ended = CancellationToken::new();
    let task = tokio::spawn(async {
        panic!("owner task failed");
    });
    let closed = binding(ended, CancellationToken::new(), task)
        .supervise(future::pending::<()>())
        .await;
    assert!(matches!(closed, Err(TeamBindingError::Teardown)));
}
