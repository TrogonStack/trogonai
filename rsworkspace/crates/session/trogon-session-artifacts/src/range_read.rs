use std::error::Error;

use tokio::io::{AsyncReadExt, sink};
use trogon_nats::jetstream::object_store::ObjectStoreGet;

use crate::RangePlan;

#[derive(Debug, thiserror::Error)]
pub enum RangeReadError<E: Error + 'static> {
    #[error("failed to open the artifact object")]
    Store(#[source] E),
    #[error("failed to read the artifact object")]
    Read(#[source] std::io::Error),
    /// The object ended before the planned range did, so it is shorter than the size on the log.
    #[error("the artifact object ended at byte {actual_end}, before the planned end at byte {expected_end}")]
    Truncated { expected_end: u64, actual_end: u64 },
}

/// Reads the bytes a [`RangePlan`] serves from the artifact object named `object`.
///
/// The object store has no ranged read, so this reads and discards the bytes before the range.
/// It does not check them against any digest: the server does not verify, and the caller checks
/// what it receives with [`check_range`](crate::check_range).
pub async fn read_range<S: ObjectStoreGet>(
    store: &S,
    object: &str,
    plan: &RangePlan,
) -> Result<Vec<u8>, RangeReadError<S::Error>> {
    let mut reader = store.get(object).await.map_err(RangeReadError::Store)?;
    let skipped = tokio::io::copy(&mut (&mut reader).take(plan.start()), &mut sink())
        .await
        .map_err(RangeReadError::Read)?;
    if skipped < plan.start() {
        return Err(RangeReadError::Truncated {
            expected_end: plan.end(),
            actual_end: skipped,
        });
    }
    let mut content = Vec::with_capacity(usize::try_from(plan.len()).unwrap_or(0));
    let read = reader
        .take(plan.len())
        .read_to_end(&mut content)
        .await
        .map_err(RangeReadError::Read)?;
    if (read as u64) < plan.len() {
        return Err(RangeReadError::Truncated {
            expected_end: plan.end(),
            actual_end: plan.start() + read as u64,
        });
    }
    Ok(content)
}
