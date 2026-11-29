#[cfg(test)]
mod tests;

use std::time::Duration;

use channel_acp_port::{BotToken, EditText, SendText, SendTyping, chunk_utf16};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use trogon_channel::{EndpointError, PlatformUserId};

use crate::constants::{EDIT_INTERVAL, MAX_RETRY_AFTER, TEXT_CHUNK_LIMIT};
use crate::parse::SlackTarget;
use crate::slack_ts::SlackTs;

/// Why a Slack Web API call failed. Slack answers most failures with HTTP 200
/// and `"ok": false`, so a refusal is its own variant, naming the method and
/// Slack's error code (`channel_not_found`, `not_in_channel`, ...).
#[derive(Debug, thiserror::Error)]
pub enum SlackApiError {
    #[error("request to Slack failed")]
    Http(#[from] reqwest::Error),
    #[error("Slack refused {method}: {error}")]
    Refused { method: &'static str, error: String },
    #[error("Slack named this bot with an id that cannot be an endpoint")]
    BotId(#[source] EndpointError),
}

/// The fields of a Web API response the bridge reads.
#[derive(Deserialize)]
struct ResponseWire<T> {
    ok: bool,
    error: Option<String>,
    #[serde(flatten)]
    body: Option<T>,
}

#[derive(Deserialize)]
struct PostedWire {
    ts: SlackTs,
}

#[derive(Deserialize)]
struct AuthTestWire {
    user_id: String,
}

/// The bridge's side of the Slack Web API, authenticated as the bot.
pub struct SlackOutbound {
    http: reqwest::Client,
    token: BotToken,
    base: String,
}

impl SlackOutbound {
    /// `base` is the Web API root, `https://slack.com/api` outside tests.
    pub fn new(http: reqwest::Client, token: BotToken, base: impl Into<String>) -> Self {
        Self {
            http,
            token,
            base: base.into(),
        }
    }

    /// Who this bot is, which decides what counts as being mentioned and which
    /// messages are its own. Asked of Slack at boot rather than configured, so
    /// the two can never disagree with the token.
    pub async fn bot_user(&self) -> Result<PlatformUserId, SlackApiError> {
        let auth: AuthTestWire = self.call("auth.test", &serde_json::json!({})).await?;
        PlatformUserId::new(auth.user_id).map_err(SlackApiError::BotId)
    }

    /// One Web API call. A rate-limited call is retried once after the wait
    /// Slack asks for, up to [`MAX_RETRY_AFTER`]: Slack limits posting per
    /// channel, and a reply refused for going too fast would otherwise be
    /// answered again from scratch.
    async fn call<B, T>(&self, method: &'static str, body: &B) -> Result<T, SlackApiError>
    where
        B: serde::Serialize + ?Sized,
        T: DeserializeOwned,
    {
        let url = format!("{}/{method}", self.base);
        let mut retried = false;
        loop {
            let response = self
                .http
                .post(&url)
                .bearer_auth(self.token.as_str())
                .json(body)
                .send()
                .await?;
            if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS && !retried {
                let wait = response
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok()?.parse().ok())
                    .map_or(Duration::from_secs(1), Duration::from_secs);
                tokio::time::sleep(wait.min(MAX_RETRY_AFTER)).await;
                retried = true;
                continue;
            }
            let wire: ResponseWire<T> = response.error_for_status()?.json().await?;
            return match (wire.ok, wire.body) {
                (true, Some(body)) => Ok(body),
                (_, _) => Err(SlackApiError::Refused {
                    method,
                    error: wire.error.unwrap_or_else(|| "unknown".to_string()),
                }),
            };
        }
    }
}

/// Slack has no typing indicator a bot can show in a conversation through the
/// Web API, so this does nothing; a reply shown while it is written is what
/// tells the user the bot is working.
impl SendTyping<SlackTarget> for SlackOutbound {
    type Error = std::convert::Infallible;
    type Output = ();

    async fn typing(&self, _to: SlackTarget) -> Result<Self::Output, Self::Error> {
        Ok(())
    }
}

impl SendText<SlackTarget> for SlackOutbound {
    type Error = SlackApiError;
    type Message = SlackTs;

    async fn send_text(&self, to: SlackTarget, text: &str) -> Result<Self::Message, Self::Error> {
        let posted: PostedWire = self
            .call(
                "chat.postMessage",
                &serde_json::json!({
                    "channel": to.channel.as_str(),
                    "thread_ts": to.thread,
                    "text": escape(text),
                }),
            )
            .await?;
        Ok(posted.ts)
    }

    fn chunks<'t>(&self, text: &'t str) -> Vec<&'t str> {
        chunk_utf16(text, TEXT_CHUNK_LIMIT)
    }
}

impl EditText<SlackTarget> for SlackOutbound {
    type Edited = SlackTs;

    async fn edit_text(&self, to: SlackTarget, sent: &SlackTs, text: &str) -> Result<Self::Edited, Self::Error> {
        let updated: PostedWire = self
            .call(
                "chat.update",
                &serde_json::json!({
                    "channel": to.channel.as_str(),
                    "ts": sent,
                    "text": escape(text),
                }),
            )
            .await?;
        Ok(updated.ts)
    }

    fn edit_interval(&self) -> Duration {
        EDIT_INTERVAL
    }
}

/// Agent text is untrusted in a channel: a hallucinated or prompt-injected
/// `<!channel>`, `<!here>` or `<@U…>` would notify its targets, and Slack reads
/// those only from `<…>`. Escaping the three characters Slack's formatting is
/// built from, as Slack documents, shows the text as written and pings nobody.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            other => escaped.push(other),
        }
    }
    escaped
}
