#[cfg(test)]
mod tests;

use std::time::Duration;

use channel_downloader::{FetchError, FetchFile, collect};
use futures::TryStreamExt as _;
use teloxide::net::{Download as _, default_reqwest_settings};
use teloxide::requests::Requester as _;
use teloxide::types::FileId;
use teloxide::{ApiError, Bot, RequestError};
use trogon_channel::PlatformRef;

use channel_telegram::reported_size;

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
        collect(body, size.unwrap_or(0), max)
            .await
            .map_err(|e| e.map_source(TelegramFetchError::from))
    }
}

fn transient(error: impl Into<TelegramFetchError>) -> FetchError<TelegramFetchError> {
    FetchError::Transient {
        source: error.into(),
        retry_after: None,
    }
}
