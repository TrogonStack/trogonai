use std::future::Future;
use std::time::Duration;

use tracing::warn;
use trogon_sandbox_contract::SnapshotAccountingRefusal;

/// Runs `step` again after each delay in `backoff` while the accounting store is unavailable, then gives up. Only for
/// steps that are safe to repeat; any other refusal returns at once.
pub(crate) async fn while_unavailable<T, F, Fut>(
    step_name: &str,
    backoff: &[Duration],
    mut step: F,
) -> Result<T, SnapshotAccountingRefusal>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, SnapshotAccountingRefusal>>,
{
    let mut delays = backoff.iter();
    loop {
        match step().await {
            Err(SnapshotAccountingRefusal::Backend) => match delays.next() {
                Some(delay) => {
                    warn!(step = step_name, "snapshot accounting unavailable; retrying");
                    tokio::time::sleep(*delay).await;
                }
                None => return Err(SnapshotAccountingRefusal::Backend),
            },
            other => return other,
        }
    }
}

#[cfg(test)]
mod tests;
