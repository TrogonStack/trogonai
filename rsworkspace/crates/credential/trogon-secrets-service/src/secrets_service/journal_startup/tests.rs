use super::{SecretsServiceError, serve_after_ready};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const LIMIT: Duration = Duration::from_secs(5);

#[tokio::test]
async fn missing_journal_authority_keeps_broker_and_releases_offline() {
    let result = serve_after_ready(
        CancellationToken::new(),
        |_, _| async { Err(SecretsServiceError::JournalHistory) },
        |_| async { panic!("release service ran without verified journals") },
    )
    .await;
    assert!(matches!(result, Err(SecretsServiceError::JournalHistory)));
}

#[tokio::test]
async fn journal_loss_stops_the_running_broker_and_waits_for_its_exit() {
    let (online, started) = tokio::sync::oneshot::channel();
    let (exited, stopped) = tokio::sync::oneshot::channel();
    let run = serve_after_ready(
        CancellationToken::new(),
        |_, ready| async move {
            ready.send(()).unwrap();
            started.await.unwrap();
            Err(SecretsServiceError::JournalHistory)
        },
        |stop| async move {
            online.send(()).unwrap();
            stop.cancelled().await;
            exited.send(()).unwrap();
            Ok(())
        },
    );
    assert!(matches!(
        tokio::time::timeout(LIMIT, run).await.unwrap(),
        Err(SecretsServiceError::JournalHistory)
    ));
    stopped.await.unwrap();
}

#[tokio::test]
async fn service_failure_cancels_the_journal_pair() {
    let run = serve_after_ready(
        CancellationToken::new(),
        |stop, ready| async move {
            ready.send(()).unwrap();
            stop.cancelled().await;
            Ok(())
        },
        |_| async { Err(SecretsServiceError::SessionLeaseConnect) },
    );
    assert!(matches!(
        tokio::time::timeout(LIMIT, run).await.unwrap(),
        Err(SecretsServiceError::SessionLeaseConnect)
    ));
}

#[tokio::test]
async fn shutdown_during_journal_startup_never_starts_releases() {
    let shutdown = CancellationToken::new();
    let run = serve_after_ready(
        shutdown.clone(),
        |stop, ready| async move {
            shutdown.cancel();
            let _ = ready.send(());
            stop.cancelled().await;
            Ok(())
        },
        |_| async { panic!("release service started during shutdown") },
    );
    tokio::time::timeout(LIMIT, run).await.unwrap().unwrap();
}
