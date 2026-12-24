use std::sync::mpsc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::*;

const T: Duration = Duration::from_secs(30);

/// A session whose thread stops after answering each request until the test lets it go on,
/// so a test can queue the next eval and shut down before the thread checks `retired`.
struct HeldSession {
    /// Dropped before `session`, whose drop joins the thread, so a failed assertion ends the
    /// test instead of waiting on a thread that is still held.
    release: mpsc::SyncSender<()>,
    session: JsSession,
    answered: mpsc::Receiver<()>,
}

fn held_session() -> Result<HeldSession, JsRuntimeError> {
    let (answered_tx, answered) = mpsc::sync_channel(1);
    let (release, release_rx) = mpsc::sync_channel::<()>(1);
    let release_rx = Mutex::new(release_rx);
    let session = JsSession::start_with_after_reply(
        64,
        Box::new(move || {
            answered_tx.send(()).ok();
            release_rx.lock().unwrap_or_else(PoisonError::into_inner).recv().ok();
        }),
    )?;
    Ok(HeldSession {
        release,
        session,
        answered,
    })
}

/// Queues an eval while the thread sits between its last reply and the `retired` check, then
/// shuts the session down so the thread drops the queued request unanswered.
async fn eval_dropped_by_shutdown(cancel_first: bool) -> Result<GuestOutcome, Box<dyn std::error::Error>> {
    let held = held_session()?;
    let cancel = CancellationToken::new();
    assert!(matches!(
        held.session.eval("1".into(), T, &cancel).await,
        GuestOutcome::Completed { .. }
    ));
    held.answered.recv()?;

    let next = held.session.eval("2".into(), T, &cancel);
    tokio::pin!(next);
    assert!(futures::poll!(next.as_mut()).is_pending(), "the eval must be queued");

    let shutdown = held.session.shutdown();
    tokio::pin!(shutdown);
    assert!(
        futures::poll!(shutdown.as_mut()).is_pending(),
        "shutdown must have marked the session retired"
    );
    if cancel_first {
        cancel.cancel();
    }
    held.release.send(())?;

    let (outcome, stopped) = tokio::time::timeout(T, async { tokio::join!(next, shutdown) }).await?;
    stopped?;
    Ok(outcome)
}

#[tokio::test]
async fn an_eval_dropped_by_shutdown_reports_cancelled() -> Result<(), Box<dyn std::error::Error>> {
    let outcome = eval_dropped_by_shutdown(false).await?;
    assert!(matches!(outcome, GuestOutcome::Cancelled { .. }), "{outcome:?}");
    Ok(())
}

#[tokio::test]
async fn an_eval_dropped_by_shutdown_after_its_cancel_reports_cancelled() -> Result<(), Box<dyn std::error::Error>> {
    let outcome = eval_dropped_by_shutdown(true).await?;
    assert!(matches!(outcome, GuestOutcome::Cancelled { .. }), "{outcome:?}");
    Ok(())
}
