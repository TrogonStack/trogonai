#[cfg(test)]
mod tests;

use std::time::Duration;

use channel_downloader::{FetchError, FetchFile, MediaFile, collect};
use reqwest::StatusCode;
use reqwest::header::RETRY_AFTER;

/// Why Discord's CDN could not hand a file over. Never names the URL: it is
/// signed, so it opens the file for whoever holds it, and the error text is
/// logged and kept in the file's failed record.
#[derive(Debug, thiserror::Error)]
pub enum DiscordFetchError {
    #[error(transparent)]
    Request(#[from] reqwest::Error),
    #[error("Discord's CDN answered {0}")]
    Status(StatusCode),
}

/// [`FetchFile`] over Discord's CDN: a plain `GET` of the URL the message
/// carried, which Discord signs, so no bot token is sent with it.
pub struct DiscordFiles {
    http: reqwest::Client,
}

impl DiscordFiles {
    /// Every request, the body it is answered with included, ends within
    /// `timeout`.
    pub fn new(timeout: Duration) -> Result<Self, reqwest::Error> {
        Ok(Self {
            http: reqwest::Client::builder().timeout(timeout).build()?,
        })
    }
}

impl FetchFile for DiscordFiles {
    type Error = DiscordFetchError;

    async fn fetch(&self, file: &MediaFile, max: u64) -> Result<Vec<u8>, FetchError<Self::Error>> {
        let response = self
            .http
            .get(&file.source)
            .send()
            .await
            .map_err(|e| transient(e.without_url().into(), None))?;
        let status = response.status();
        if !status.is_success() {
            return Err(refusal(status, retry_after(&response)));
        }
        let reported = response.content_length();
        if let Some(size) = reported.filter(|size| *size > max) {
            return Err(FetchError::TooLarge { size, max });
        }
        collect(response.bytes_stream(), reported.unwrap_or(0), max)
            .await
            .map_err(|e| e.map_source(|source| DiscordFetchError::from(source.without_url())))
    }
}

/// What a non-success status means. A link that expired, or a file that was
/// deleted, gets the same answer however often it is asked; a rate limit or a
/// failing server may not.
fn refusal(status: StatusCode, retry_after: Option<Duration>) -> FetchError<DiscordFetchError> {
    match status {
        StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::GONE => {
            FetchError::Refused(DiscordFetchError::Status(status))
        }
        _ => transient(DiscordFetchError::Status(status), retry_after),
    }
}

fn transient(source: DiscordFetchError, retry_after: Option<Duration>) -> FetchError<DiscordFetchError> {
    FetchError::Transient { source, retry_after }
}

/// How long Discord asked to be left alone, in whole seconds, if it said.
fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    response
        .headers()
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .map(Duration::from_secs_f64)
}
