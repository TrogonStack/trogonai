use super::*;
use anyhow::{Context as _, ensure};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::{Mutex, oneshot};

type TestResult = Result<()>;

fn stopped(result: Result<()>, expected: CpuStop) -> TestResult {
    let Err(error) = result else {
        anyhow::bail!("capture succeeded after CPU stop");
    };
    ensure!(
        error.downcast_ref::<CpuStop>() == Some(&expected),
        "capture lost its typed CPU stop reason"
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum PendingIo {
    Write,
    Read,
    RetryDelay,
}
#[derive(Clone, Copy)]
enum StopTrigger {
    Exhausted,
    AccountingChannelClosed,
}

async fn blocked_child(stage: PendingIo, trigger: StopTrigger) -> TestResult {
    let child = Arc::new(Mutex::new(()));
    let owned = Arc::clone(&child);
    let (sender, outcome) = watch::channel(None);
    let budget = CaptureBudget::new(Some(outcome));
    let (ready, started) = oneshot::channel();
    let mut operation = tokio::spawn(async move {
        budget
            .run(async move {
                let _child_guard = owned.lock().await;
                let (mut pipe, _peer) = tokio::io::duplex(1);
                ready
                    .send(())
                    .map_err(|_| anyhow::anyhow!("capture readiness receiver closed"))?;
                match stage {
                    PendingIo::Write => pipe.write_all(&[1, 2]).await?,
                    PendingIo::Read => {
                        let mut byte = [0];
                        pipe.read_exact(&mut byte).await?;
                    }
                    PendingIo::RetryDelay => tokio::time::sleep(Duration::from_secs(3600)).await,
                }
                Ok(())
            })
            .await
    });
    tokio::time::timeout(Duration::from_secs(1), started).await??;
    ensure!(child.try_lock().is_err(), "fixture did not hold the child lock");
    let expected = match trigger {
        StopTrigger::Exhausted => {
            sender.send_replace(Some(CpuStop::Exhausted));
            CpuStop::Exhausted
        }
        StopTrigger::AccountingChannelClosed => {
            drop(sender);
            CpuStop::AccountingLost
        }
    };
    let result = tokio::time::timeout(Duration::from_millis(250), &mut operation).await;
    if result.is_err() {
        operation.abort();
        let _ = operation.await;
    }
    ensure!(
        result.is_ok(),
        "CPU stop left snapshot I/O waiting while the child lock was held"
    );
    stopped(result??, expected)?;
    ensure!(
        child.try_lock().is_ok(),
        "CPU stop retained the child lock needed by termination"
    );
    Ok(())
}

#[tokio::test]
async fn cpu_stop_preempts_every_pending_await_with_the_child_lock_held() -> TestResult {
    for stage in [PendingIo::Write, PendingIo::Read, PendingIo::RetryDelay] {
        blocked_child(stage, StopTrigger::Exhausted).await?;
    }
    Ok(())
}

#[tokio::test]
async fn closed_accounting_channel_preempts_pending_capture_and_releases_child_lock() -> TestResult {
    blocked_child(PendingIo::Read, StopTrigger::AccountingChannelClosed).await
}

#[tokio::test]
async fn already_stopped_capture_never_polls_the_operation() -> TestResult {
    let (_sender, outcome) = watch::channel(Some(CpuStop::Exhausted));
    let budget = CaptureBudget::new(Some(outcome));
    let polled = AtomicBool::new(false);
    let result = budget
        .run(async {
            polled.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await;
    stopped(result, CpuStop::Exhausted)?;
    ensure!(
        !polled.load(Ordering::SeqCst),
        "already stopped capture polled its operation"
    );
    Ok(())
}

#[tokio::test]
async fn stop_arriving_with_ready_completion_cannot_return_capture_success() -> TestResult {
    let (sender, outcome) = watch::channel(None);
    let budget = CaptureBudget::new(Some(outcome));
    let result = budget
        .run(async {
            sender.send_replace(Some(CpuStop::Exhausted));
            Ok(())
        })
        .await;
    stopped(result, CpuStop::Exhausted)
}

#[tokio::test]
async fn native_capture_preserves_the_original_operation_without_accounting_channel() -> TestResult {
    let budget = CaptureBudget::new(None);
    ensure!(
        budget.run(async { Ok(42) }).await? == 42,
        "native operation result changed"
    );
    let result = budget
        .run::<()>(async { Err(std::io::Error::other("synthetic native operation").into()) })
        .await;
    let error = result.err().context("native error was replaced by success")?;
    ensure!(
        error.downcast_ref::<std::io::Error>().is_some(),
        "native error type changed"
    );
    Ok(())
}
