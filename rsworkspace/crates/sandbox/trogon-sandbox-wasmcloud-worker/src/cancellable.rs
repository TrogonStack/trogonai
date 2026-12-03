use std::future::Future;

use tokio_util::sync::CancellationToken;

use crate::WasmcloudLeaseError;

/// Runs `work` unless `cancel` fires first, in which case the work is dropped.
pub(crate) async fn cancellable<T>(
    cancel: &CancellationToken,
    work: impl Future<Output = Result<T, WasmcloudLeaseError>>,
) -> Result<T, WasmcloudLeaseError> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(WasmcloudLeaseError::Cancelled),
        result = work => result,
    }
}
