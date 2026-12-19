use std::future::Future;
use std::time::Duration;

use bollard::errors::Error;
use futures::{Stream, StreamExt};

use crate::DockerError;

/// The next item of a streamed response body, or `None` at its end, failing once `idle` passes without one.
///
/// bollard's client timeout ends when the response headers arrive, so without this a daemon that stalls mid-body
/// would hang the caller forever. Time the caller spends on an item does not count against `idle`.
///
/// bollard's timeout on the headers, which can expire first on the first item, is reported as the same stall.
pub async fn next_within_idle<S, T>(
    stream: &mut S,
    operation: &'static str,
    idle: Duration,
) -> Result<Option<S::Item>, DockerError>
where
    S: Stream<Item = Result<T, Error>> + Unpin,
{
    match within_idle(stream.next(), operation, idle).await? {
        Some(Err(Error::RequestTimeoutError)) => Err(DockerError::StreamStalled { operation, idle }),
        item => Ok(item),
    }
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

#[cfg(test)]
mod tests;
