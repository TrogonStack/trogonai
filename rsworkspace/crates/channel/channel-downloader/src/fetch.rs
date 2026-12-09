#[cfg(test)]
mod tests;

use std::time::Duration;

use crate::media_message::MediaFile;
use futures::{Stream, TryStreamExt as _};

/// Why a file could not be fetched, sorted by whether trying again could help.
#[derive(Debug, thiserror::Error)]
pub enum FetchError<E: std::error::Error + 'static> {
    #[error("the file is {size} bytes, over the {max}-byte limit")]
    TooLarge { size: u64, max: u64 },
    /// The platform said less, or nothing, and sent more.
    #[error("the file ran past the {max}-byte limit as it arrived")]
    RanPastLimit { max: u64 },
    /// The platform refused for a reason it names, such as a handle that is
    /// not one. Asking again gets the same answer.
    #[error("the platform refused the file")]
    Refused(#[source] E),
    /// The network, a timeout, a rate limit, or an answer the platform's
    /// client has no name for, which is also what a failing server sends:
    /// worth another delivery.
    #[error("the file could not be fetched this time")]
    Transient {
        source: E,
        /// How long the platform asked to be left alone, if it did.
        retry_after: Option<Duration>,
    },
}

impl<E: std::error::Error + 'static> FetchError<E> {
    /// The same failure, with its cause turned into another error type.
    pub fn map_source<F: std::error::Error + 'static>(self, map: impl FnOnce(E) -> F) -> FetchError<F> {
        match self {
            Self::TooLarge { size, max } => FetchError::TooLarge { size, max },
            Self::RanPastLimit { max } => FetchError::RanPastLimit { max },
            Self::Refused(source) => FetchError::Refused(map(source)),
            Self::Transient { source, retry_after } => FetchError::Transient {
                source: map(source),
                retry_after,
            },
        }
    }
}

/// Fetch a file's bytes, up to `max` of them, from its `source`. One
/// operation: the only thing the downloader asks of a platform besides
/// reading its messages.
#[allow(async_fn_in_trait)]
pub trait FetchFile {
    type Error: std::error::Error + 'static;

    async fn fetch(&self, file: &MediaFile, max: u64) -> Result<Vec<u8>, FetchError<Self::Error>>;
}

/// The wait a `Retry-After` header asks for, given in seconds, whole or not,
/// as Discord and Slack both send it. `None` for one that is not a number of
/// seconds, such as an HTTP date, which neither sends.
pub fn retry_after(seconds: &str) -> Option<Duration> {
    seconds
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .map(Duration::from_secs_f64)
}

/// Read `body` whole, or stop at the chunk that takes it past `max`. The
/// `reported` size only sizes the buffer, and never past `max`, so a platform
/// that overstates a file cannot make it allocate beyond the limit; what
/// arrives is what is counted. A body that breaks off is transient.
pub async fn collect<E: std::error::Error + 'static>(
    body: impl Stream<Item = Result<impl AsRef<[u8]>, E>>,
    reported: u64,
    max: u64,
) -> Result<Vec<u8>, FetchError<E>> {
    let mut body = std::pin::pin!(body);
    let mut bytes = Vec::with_capacity(usize::try_from(reported.min(max)).unwrap_or(0));
    while let Some(chunk) = body.try_next().await.map_err(|source| FetchError::Transient {
        source,
        retry_after: None,
    })? {
        let chunk = chunk.as_ref();
        if u64::try_from(bytes.len() + chunk.len()).unwrap_or(u64::MAX) > max {
            return Err(FetchError::RanPastLimit { max });
        }
        bytes.extend_from_slice(chunk);
    }
    Ok(bytes)
}
