#[cfg(test)]
mod tests;

use std::time::Duration;

use futures::{Stream, TryStreamExt as _};
use teloxide::net::{Download as _, default_reqwest_settings};
use teloxide::requests::Requester as _;
use teloxide::types::FileId;
use teloxide::{ApiError, Bot, RequestError};
use trogon_channel::PlatformRef;

use channel_telegram::reported_size;

/// Why a file could not be fetched, sorted by whether trying again could help.
#[derive(Debug, thiserror::Error)]
pub enum FetchError<E: std::error::Error + 'static> {
    #[error("the file is {size} bytes, over the {max}-byte limit")]
    TooLarge { size: u64, max: u64 },
    /// The platform said less, or nothing, and sent more.
    #[error("the file ran past the {max}-byte limit as it arrived")]
    RanPastLimit { max: u64 },
    /// Telegram refused for a reason teloxide knows, such as a handle that is
    /// not one. Asking again gets the same answer.
    #[error("Telegram refused the file")]
    Refused(#[source] E),
    /// The network, a timeout, a rate limit, or an answer teloxide has no name
    /// for, which is also what a failing server sends: worth another delivery.
    #[error("the file could not be fetched this time")]
    Transient {
        source: E,
        /// How long Telegram asked to be left alone, if it did.
        retry_after: Option<Duration>,
    },
}

/// Redeem a platform handle for its bytes, up to `max` of them. One
/// operation: the only thing the downloader asks of a platform.
#[allow(async_fn_in_trait)]
pub trait FetchFile {
    type Error: std::error::Error + 'static;

    async fn fetch(&self, handle: &PlatformRef, max: u64) -> Result<Vec<u8>, FetchError<Self::Error>>;
}

/// Why the Bot API could not hand a file over.
#[derive(Debug, thiserror::Error)]
pub enum TelegramFetchError {
    #[error(transparent)]
    Request(#[from] RequestError),
    #[error(transparent)]
    Download(#[from] teloxide::DownloadError),
}

/// A bot whose every request, the body it is answered with included, ends
/// within `timeout`. Said here rather than left to teloxide's default, which is
/// meant for API calls and not for files.
pub fn bot(token: &str, timeout: Duration) -> Result<Bot, RequestError> {
    let client = default_reqwest_settings().timeout(timeout).build()?;
    Ok(Bot::with_client(token, client))
}

/// [`FetchFile`] over the Bot API: `getFile` for the path, then the download.
pub struct TelegramFiles {
    bot: Bot,
}

impl TelegramFiles {
    pub fn new(bot: Bot) -> Self {
        Self { bot }
    }
}

impl FetchFile for TelegramFiles {
    type Error = TelegramFetchError;

    async fn fetch(&self, handle: &PlatformRef, max: u64) -> Result<Vec<u8>, FetchError<Self::Error>> {
        let file = match self.bot.get_file(FileId(handle.as_str().to_string())).await {
            Ok(file) => file,
            Err(e @ RequestError::Api(ApiError::Unknown(_))) => return Err(transient(e)),
            Err(e @ RequestError::Api(_)) => return Err(FetchError::Refused(e.into())),
            Err(RequestError::RetryAfter(wait)) => {
                return Err(FetchError::Transient {
                    source: RequestError::RetryAfter(wait).into(),
                    retry_after: Some(wait.duration()),
                });
            }
            Err(e) => return Err(transient(e)),
        };
        let size = reported_size(&file.meta);
        if let Some(size) = size.filter(|size| *size > max) {
            return Err(FetchError::TooLarge { size, max });
        }
        let body = self
            .bot
            .download_file_stream(&file.path)
            .map_err(teloxide::DownloadError::from);
        collect(body, size.unwrap_or(0), max).await
    }
}

fn transient(error: impl Into<TelegramFetchError>) -> FetchError<TelegramFetchError> {
    FetchError::Transient {
        source: error.into(),
        retry_after: None,
    }
}

/// Read `body` whole, or stop at the chunk that takes it past `max`. The
/// `reported` size only sizes the buffer: Telegram may leave it out or
/// understate it, so what arrives is what is counted.
async fn collect(
    body: impl Stream<Item = Result<impl AsRef<[u8]>, teloxide::DownloadError>>,
    reported: u64,
    max: u64,
) -> Result<Vec<u8>, FetchError<TelegramFetchError>> {
    let mut body = std::pin::pin!(body);
    let mut bytes = Vec::with_capacity(usize::try_from(reported).unwrap_or(0));
    while let Some(chunk) = body.try_next().await.map_err(transient)? {
        let chunk = chunk.as_ref();
        if u64::try_from(bytes.len() + chunk.len()).unwrap_or(u64::MAX) > max {
            return Err(FetchError::RanPastLimit { max });
        }
        bytes.extend_from_slice(chunk);
    }
    Ok(bytes)
}
