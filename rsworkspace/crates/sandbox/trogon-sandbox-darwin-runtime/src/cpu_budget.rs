mod guard;
pub(crate) use guard::CaptureBudget;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CpuStop {
    Exhausted,
    AccountingLost,
}

impl std::fmt::Display for CpuStop {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Exhausted => "guest CPU budget exhausted",
            Self::AccountingLost => "guest CPU accounting unavailable",
        })
    }
}
impl std::error::Error for CpuStop {}

#[cfg(any(target_os = "linux", target_os = "macos"))]
const SAMPLE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

pub(crate) async fn supervise(
    backend: crate::preflight::Backend,
    child: std::sync::Arc<tokio::sync::Mutex<tokio::process::Child>>,
    budget: std::time::Duration,
    outcome: tokio::sync::watch::Sender<Option<CpuStop>>,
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
        use anyhow::Context as _;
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
                    Ok(_) => CpuStop::Exhausted,
                    Err(_) => CpuStop::AccountingLost,
                };
                outcome.send_replace(Some(reason));
                let mut engine = child.lock().await;
                let _ = engine.kill().await;
                break;
            }
        })))
    }
}
