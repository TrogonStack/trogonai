use std::future::Future;
use std::time::Duration;

use futures::{Stream, StreamExt};

use crate::DockerError;

/// The next item of a streamed response body, or `None` at its end, failing once `idle` passes without one.
///
/// bollard's client timeout ends when the response headers arrive, so without this a daemon that stalls mid-body
/// would hang the caller forever. Time the caller spends on an item does not count against `idle`.
pub async fn next_within_idle<S>(
    stream: &mut S,
    operation: &'static str,
    idle: Duration,
) -> Result<Option<S::Item>, DockerError>
where
    S: Stream + Unpin,
{
    within_idle(stream.next(), operation, idle).await
}

/// What `future` resolves to, failing once `idle` passes without it.
pub(crate) async fn within_idle<F: Future>(
    future: F,
    operation: &'static str,
    idle: Duration,
) -> Result<F::Output, DockerError> {
    tokio::time::timeout(idle, future)
        .await
        .map_err(|_| DockerError::StreamStalled { operation, idle })
}
