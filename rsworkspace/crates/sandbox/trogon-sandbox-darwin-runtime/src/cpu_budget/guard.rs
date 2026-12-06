use super::CpuStopError as CpuStop;
use anyhow::Result;
use std::future::Future;
use tokio::sync::watch;

pub(crate) struct CaptureBudget {
    outcome: Option<watch::Receiver<Option<CpuStop>>>,
}
impl CaptureBudget {
    pub(crate) fn new(outcome: Option<watch::Receiver<Option<CpuStop>>>) -> Self {
        Self { outcome }
    }
    pub(crate) fn is_enforced(&self) -> bool {
        self.outcome.is_some()
    }
    pub(crate) fn check(&self) -> Result<()> {
        let Some(outcome) = &self.outcome else {
            return Ok(());
        };
        if let Some(reason) = *outcome.borrow() {
            return Err(reason.into());
        }
        if outcome.has_changed().is_err() {
            return Err(CpuStop::AccountingLost.into());
        }
        Ok(())
    }
    pub(crate) async fn run<T>(&self, operation: impl Future<Output = Result<T>>) -> Result<T> {
        self.check()?;
        let Some(outcome) = &self.outcome else {
            return operation.await;
        };
        let mut changes = outcome.clone();
        tokio::select! {
            biased;
            changed = changes.wait_for(|value| value.is_some()) => {
                let reason = match changed {
                    Ok(value) => (*value).unwrap_or(CpuStop::AccountingLost),
                    Err(_) => CpuStop::AccountingLost,
                };
                Err(reason.into())
            }
            result = operation => {
                self.check()?;
                result
            }
        }
    }
}

#[cfg(test)]
mod tests;
