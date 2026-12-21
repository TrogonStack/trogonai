use super::*;
use std::future::Future as _;
use std::task::{Context as TaskContext, Waker};

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn cancelling_stop_while_the_child_is_locked_keeps_its_cpu_supervisor() -> Result<()> {
    let child = Arc::new(Mutex::new(
        Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?,
    ));
    let (outcome, cpu_stop) = tokio::sync::watch::channel(None);
    let budget = crate::cpu_budget::supervise(
        crate::preflight::Backend::Wasmtime,
        child.clone(),
        Duration::from_secs(60),
        outcome,
    )
    .await?;
    let mut process = HostProcess {
        cpu_stop,
        budget,
        child: Some(child.clone()),
        dir: None,
        lock: None,
        events: None,
    };
    let guard = child.lock().await;
    let mut stopping = Box::pin(process.stop());
    let pending = stopping
        .as_mut()
        .poll(&mut TaskContext::from_waker(Waker::noop()))
        .is_pending();
    drop(stopping);
    let still_supervised = process.budget.as_ref().is_some_and(|task| !task.is_finished());
    drop(guard);
    process.stop().await?;
    ensure!(pending, "stop did not block on the held child mutex");
    ensure!(
        still_supervised,
        "cancelling stop left the live owned child unsupervised"
    );
    Ok(())
}
