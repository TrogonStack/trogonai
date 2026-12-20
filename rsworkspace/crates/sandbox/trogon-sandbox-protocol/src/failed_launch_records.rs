use async_trait::async_trait;
use trogon_sandbox_contract::LeaseError;

use crate::MAX_CUSTODY_ATTEMPTS;

/// Durable records of command launches, as the worker that started a launch ends the record of one that failed.
#[async_trait]
pub trait FailedLaunchRecords: Sync {
    /// A record together with the revision it was read at.
    type Stored: Send + Sync;

    fn is_canceled(stored: &Self::Stored) -> bool;

    /// Ends the record as failed, or as canceled when a cancellation came first. `false` when another writer replaced
    /// the record since it was read.
    async fn end(&self, stored: &Self::Stored) -> Result<bool, LeaseError>;

    async fn reload(&self, stored: &Self::Stored) -> Result<Self::Stored, LeaseError>;
}

/// Ends the record of a launch that left nothing behind.
///
/// The record may have moved on since `stored` was read, also when only the reply of a write was lost. The launch alone
/// lets its command start, so no phase it recorded means that the command ever ran. Only a cancellation settles the
/// record from outside, and that answer stays.
pub async fn settle_failed_launch<R: FailedLaunchRecords + ?Sized>(
    records: &R,
    mut stored: R::Stored,
) -> Result<(), LeaseError> {
    for _ in 0..MAX_CUSTODY_ATTEMPTS {
        if records.end(&stored).await? {
            return Ok(());
        }
        stored = records.reload(&stored).await?;
        if R::is_canceled(&stored) {
            return Ok(());
        }
    }
    Err(LeaseError::Backend {
        message: "the record of the failed command launch kept changing".into(),
    })
}

/// What a retry of a launch key learns once its launch is recorded as failed.
pub fn failed_launch_retry() -> LeaseError {
    LeaseError::Backend {
        message: "the command launch failed before its command started; launch it under a new launch_key".into(),
    }
}
