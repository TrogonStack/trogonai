#[cfg(test)]
mod tests;

use std::time::Duration;

use channel_acp_port::BotToken;
use channel_downloader::{FetchError, FetchFile, MediaFile, collect};
use reqwest::header::{CONTENT_TYPE, RETRY_AFTER};
use reqwest::redirect::Policy;
use reqwest::{StatusCode, Url};
use url::Origin;

/// How many redirects a fetch follows.
const MAX_REDIRECTS: usize = 5;

/// Why Slack could not hand a file over. Never names the URL, which names the
/// file and the workspace, and never the token.
#[derive(Debug, thiserror::Error)]
pub enum SlackFetchError {
    #[error(transparent)]
    Request(#[from] reqwest::Error),
    #[error("Slack answered {0}")]
    Status(StatusCode),
    #[error("the file's URL is not on Slack's file host, so the bot token is not sent there")]
    ForeignHost,
    #[error("Slack redirected the request down to plain HTTP, or too many times")]
    Redirected,
    #[error("Slack answered with a web page instead of the file; does the bot token have files:read?")]
    WebPage,
}

/// Why the client could not be built.
#[derive(Debug, thiserror::Error)]
pub enum SlackFilesError {
    #[error("the Slack file host {0:?} is not a URL")]
    FilesBase(String),
    #[error(transparent)]
    Client(#[from] reqwest::Error),
}

/// [`FetchFile`] over Slack's file host: a `GET` of the file's private URL,
/// which Slack serves only to a request that carries the bot token.
///
/// The token goes only to `files_base`'s origin: a file named anywhere else is
/// refused unasked. A redirect is followed on the same scheme, so a file Slack
/// serves from another host still arrives, but never with the token, which
/// the client drops at the first hop to another host (and never restores).
/// A host that still wants it refuses, and the file is recorded failed.
pub struct SlackFiles {
    http: reqwest::Client,
    token: BotToken,
    /// Where the token may be sent.
    files_origin: Origin,
}

impl SlackFiles {
    /// Every request, the body it is answered with included, ends within
    /// `timeout`.
    pub fn new(timeout: Duration, token: BotToken, files_base: &str) -> Result<Self, SlackFilesError> {
        let files_base = Url::parse(files_base).map_err(|_| SlackFilesError::FilesBase(files_base.to_string()))?;
        let scheme = files_base.scheme().to_owned();
        let redirects = Policy::custom(move |attempt| {
            if may_follow(attempt.url(), attempt.previous().len(), &scheme) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        });
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(timeout)
                .redirect(redirects)
                .build()?,
            token,
            files_origin: files_base.origin(),
        })
    }
}

impl FetchFile for SlackFiles {
    type Error = SlackFetchError;

    async fn fetch(&self, file: &MediaFile, max: u64) -> Result<Vec<u8>, FetchError<Self::Error>> {
        let url = Url::parse(&file.source)
            .ok()
            .filter(|url| url.origin() == self.files_origin)
            .ok_or(FetchError::Refused(SlackFetchError::ForeignHost))?;
        let response = self
            .http
            .get(url)
            .bearer_auth(self.token.as_str())
            .send()
            .await
            .map_err(|e| transient(e.without_url().into(), None))?;
        let status = response.status();
        if !status.is_success() {
            return Err(refusal(status, retry_after(&response)));
        }
        // Without files:read Slack answers the file's URL with its sign-in
        // page, as a success; stored, it would pass for the file.
        if serves_a_page(&response) && !file.attachment.mime.as_str().starts_with("text/html") {
            return Err(FetchError::Refused(SlackFetchError::WebPage));
        }
        let reported = response.content_length();
        if let Some(size) = reported.filter(|size| *size > max) {
            return Err(FetchError::TooLarge { size, max });
        }
        collect(response.bytes_stream(), reported.unwrap_or(0), max)
            .await
            .map_err(|e| e.map_source(|source| SlackFetchError::from(source.without_url())))
    }
}

/// What a non-success status means. A redirect is one that was not followed:
/// down to plain HTTP, or one too many. A token that may not read the file, or
/// a file that was deleted, gets the same answer however often it is asked; a
/// rate limit or a failing server may not.
fn refusal(status: StatusCode, retry_after: Option<Duration>) -> FetchError<SlackFetchError> {
    if status.is_redirection() {
        return FetchError::Refused(SlackFetchError::Redirected);
    }
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND | StatusCode::GONE => {
            FetchError::Refused(SlackFetchError::Status(status))
        }
        _ => transient(SlackFetchError::Status(status), retry_after),
    }
}

fn transient(source: SlackFetchError, retry_after: Option<Duration>) -> FetchError<SlackFetchError> {
    FetchError::Transient { source, retry_after }
}

/// How long Slack asked to be left alone, if it said.
fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    channel_downloader::retry_after(response.headers().get(RETRY_AFTER)?.to_str().ok()?)
}

/// Whether the answer is an HTML page.
fn serves_a_page(response: &reqwest::Response) -> bool {
    response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim_start().to_ascii_lowercase().starts_with("text/html"))
}

/// Whether a fetch follows a redirect to `next` after `hops` of them: on the
/// scheme it started on, so HTTPS never drops to plain HTTP, and not forever.
fn may_follow(next: &Url, hops: usize, scheme: &str) -> bool {
    hops < MAX_REDIRECTS && next.scheme() == scheme
}
