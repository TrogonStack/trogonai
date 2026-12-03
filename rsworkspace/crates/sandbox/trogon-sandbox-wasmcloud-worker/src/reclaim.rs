use std::time::Duration;

use tokio::time::{Instant, sleep, timeout_at};

use crate::{HostControl, HostControlError, ReclaimError, WorkloadOwner};

/// Stops an owned workload and confirms absence. An unacknowledged start can commit after the
/// stop, so it requires a successful stop and continuous observed absence across a settle window.
pub(crate) async fn reclaim(
    host: &dyn HostControl,
    namespace: &str,
    name: &str,
    owner: &WorkloadOwner,
    timeout: Duration,
    poll: Duration,
    settle: Duration,
) -> Result<bool, ReclaimError> {
    let deadline = Instant::now() + timeout;
    let call_budget = (timeout / 3).min(Duration::from_secs(5));
    let mut last = None;
    let mut absent_since = None;
    let mut deleted = false;
    let mut stopped = false;
    loop {
        match timeout_at(deadline.min(Instant::now() + call_budget), host.get(namespace, name)).await {
            Ok(Ok(None)) if settle.is_zero() => return Ok(deleted),
            Ok(Ok(None)) if stopped => {
                let since = absent_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= settle {
                    return Ok(deleted);
                }
            }
            Ok(Ok(Some(entry))) if !owner.owns(&entry) => return Err(ReclaimError::Foreign(name.to_string())),
            Ok(Ok(entry)) => {
                deleted |= entry.is_some();
                absent_since = None;
                match timeout_at(deadline.min(Instant::now() + call_budget), host.delete(namespace, name)).await {
                    Ok(Ok(())) => stopped = true,
                    Ok(Err(error)) => {
                        last = Some(error);
                        stopped = false;
                    }
                    Err(_) => {
                        last = Some(HostControlError::Timeout);
                        stopped = false;
                    }
                }
            }
            Ok(Err(error)) => {
                last = Some(error);
                absent_since = None;
                // Ownership was checked before sending this start. A failed status does not
                // relieve us of stopping the request that may still commit.
                if !settle.is_zero() {
                    stopped = matches!(
                        timeout_at(deadline.min(Instant::now() + call_budget), host.delete(namespace, name)).await,
                        Ok(Ok(()))
                    );
                }
            }
            Err(_) => {
                last = Some(HostControlError::Timeout);
                absent_since = None;
                if !settle.is_zero() && Instant::now() < deadline {
                    stopped = matches!(
                        timeout_at(deadline.min(Instant::now() + call_budget), host.delete(namespace, name)).await,
                        Ok(Ok(()))
                    );
                }
            }
        }
        if timeout_at(deadline, sleep(poll)).await.is_err() {
            break;
        }
    }
    Err(ReclaimError::Unconfirmed {
        name: name.to_string(),
        last,
    })
}
