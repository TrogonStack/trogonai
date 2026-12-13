#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::constants::SAMPLE_INTERVAL;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use anyhow::Context as _;

mod guard;
pub(crate) use guard::CaptureBudget;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CpuStopError {
    #[error("guest CPU budget exhausted")]
    Exhausted,
    #[error("guest CPU accounting unavailable")]
    AccountingLost,
}

pub(crate) async fn supervise(
    backend: crate::preflight::Backend,
    child: std::sync::Arc<tokio::sync::Mutex<tokio::process::Child>>,
    budget: std::time::Duration,
    outcome: tokio::sync::watch::Sender<Option<CpuStopError>>,
) -> anyhow::Result<Option<tokio::task::JoinHandle<()>>> {
    if backend != crate::preflight::Backend::Wasmtime {
        return Ok(None);
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (child, budget, outcome);
        Ok(None)
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let pid = child
            .lock()
            .await
            .id()
            .context("guest host exited before CPU supervision")?;
        #[cfg(target_os = "linux")]
        let clock = {
            let hz = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) })?;
            linux::ProcessClock::open(pid, std::process::id(), hz)?
        };
        #[cfg(target_os = "macos")]
        let clock = macos::ProcessClock::open(pid)?;
        clock.read()?;
        Ok(Some(tokio::spawn(async move {
            loop {
                let reason = match clock.read() {
                    Ok(value) if value < budget => {
                        tokio::time::sleep(SAMPLE_INTERVAL).await;
                        continue;
                    }
                    Ok(_) => CpuStopError::Exhausted,
                    Err(_) => CpuStopError::AccountingLost,
                };
                outcome.send_replace(Some(reason));
                let mut engine = child.lock().await;
                let _ = engine.kill().await;
                break;
            }
        })))
    }
}

#[cfg(test)]
mod tests;
