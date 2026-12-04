#[cfg(test)]
mod tests;

use std::time::Duration;

use channel_acp_port::{BotToken, EditText, SendText, SendTyping, chunk_utf16};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use trogon_channel::{EndpointError, PlatformUserId};

use crate::constants::{EDIT_INTERVAL, MAX_RETRY_AFTER, POST_EVERY, TEXT_CHUNK_LIMIT, UPDATE_EVERY};
use crate::pace::{Limit, Pace};
use crate::parse::SlackTarget;
use crate::slack_channel_id::{SlackChannelId, SlackChannelIdError};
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
    #[error("Slack's answer to {method} was not what it documents")]
    Body {
        method: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error("Slack named this bot with an id that cannot be an endpoint")]
    BotId(#[source] EndpointError),
    #[error("Slack posted the message to a channel id it cannot be edited in")]
    PostedChannel(#[source] SlackChannelIdError),
}

/// Whether a Web API call succeeded, which every response says the same way.
#[derive(Deserialize)]
struct StatusWire {
    ok: bool,
    error: Option<String>,
}

#[derive(Deserialize)]
struct PostedWire {
    ts: SlackTs,
}

/// What `chat.postMessage` answers: the message and the conversation it
/// landed in, which is not the one asked for when the target was a user id.
#[derive(Deserialize)]
struct PostMessageAnswerWire {
    channel: String,
    ts: SlackTs,
}

/// A message this bridge posted, named the way `chat.update` needs it: by the
/// conversation Slack put it in and its ts. A reply addressed to a user id
/// lands in their DM with the app, and only that DM's own id can edit it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlackMessage {
    pub channel: SlackChannelId,
    pub ts: SlackTs,
}

/// A `chat.postMessage` body. A top-level message leaves `thread_ts` out:
/// Slack refuses a null or empty one with `invalid_ts`.
#[derive(Serialize)]
struct PostMessageWire<'a> {
    channel: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    thread_ts: Option<SlackTs>,
    text: String,
}

/// A `chat.update` body: the message `ts` names gets `text` instead.
#[derive(Serialize)]
struct UpdateWire<'a> {
    channel: &'a str,
    ts: SlackTs,
    text: String,
}

/// The body of a call that takes no arguments, such as `auth.test`.
#[derive(Serialize)]
struct EmptyWire {}

#[derive(Deserialize)]
struct AuthTestWire {
    user_id: String,
}

/// The bridge's side of the Slack Web API, authenticated as the bot.
pub struct SlackOutbound {
    http: reqwest::Client,
    token: BotToken,
    base: String,
    pace: Pace,
}

impl SlackOutbound {
    /// `base` is the Web API root, `https://slack.com/api` unless the
    /// deployment is on another Slack (GovSlack).
    pub fn new(http: reqwest::Client, token: BotToken, base: impl Into<String>) -> Self {
        Self {
            http,
            token,
            base: base.into(),
            pace: Pace::new(UPDATE_EVERY, POST_EVERY),
        }
    }

    /// Who this bot is, which decides what counts as being mentioned and which
    /// messages are its own. Asked of Slack at boot rather than configured, so
    /// the two can never disagree with the token.
    pub async fn bot_user(&self) -> Result<PlatformUserId, SlackApiError> {
        let auth: AuthTestWire = self.call("auth.test", Limit::Unpaced, &EmptyWire {}).await?;
        PlatformUserId::new(auth.user_id).map_err(SlackApiError::BotId)
    }

    /// One Web API call, admitted by the shared [`Pace`]. A rate-limited call
    /// pauses every call for the wait Slack asks (up to [`MAX_RETRY_AFTER`])
    /// and is tried once more, since a reply refused for going too fast would
    /// otherwise be answered again from scratch.
    async fn call<B, T>(&self, method: &'static str, limit: Limit, body: &B) -> Result<T, SlackApiError>
    where
        B: serde::Serialize + ?Sized,
        T: DeserializeOwned,
    {
        let url = format!("{}/{method}", self.base);
        let mut response = self.post(&url, limit, body).await?;
        if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            self.pace.pause(retry_after(&response).min(MAX_RETRY_AFTER));
            // Released before the wait, so its connection goes back to the pool.
            drop(response);
            response = self.post(&url, limit, body).await?;
        }
        let bytes = response.error_for_status()?.bytes().await?;
        let body_error = |source| SlackApiError::Body { method, source };
        let status: StatusWire = serde_json::from_slice(&bytes).map_err(body_error)?;
        if !status.ok {
            return Err(SlackApiError::Refused {
                method,
                error: status.error.unwrap_or_else(|| "unknown".to_string()),
            });
        }
        serde_json::from_slice(&bytes).map_err(body_error)
    }

    async fn post<B>(&self, url: &str, limit: Limit, body: &B) -> Result<reqwest::Response, reqwest::Error>
    where
        B: serde::Serialize + ?Sized,
    {
        self.pace.admit(limit).await;
        self.http
            .post(url)
            .bearer_auth(self.token.as_str())
            .json(body)
            .send()
            .await
    }
}

/// How long Slack asks a rate-limited caller to wait, a second if it does
/// not say.
fn retry_after(response: &reqwest::Response) -> Duration {
    response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok()?.parse().ok())
        .map_or(Duration::from_secs(1), Duration::from_secs)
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
    type Message = SlackMessage;

    async fn send_text(&self, to: SlackTarget, text: &str) -> Result<Self::Message, Self::Error> {
        let posted: PostMessageAnswerWire = self
            .call(
                "chat.postMessage",
                Limit::Post(to.channel),
                &PostMessageWire {
                    channel: to.channel.as_str(),
                    thread_ts: to.thread,
                    text: escape(text),
                },
            )
            .await?;
        Ok(SlackMessage {
            channel: SlackChannelId::new(&posted.channel).map_err(SlackApiError::PostedChannel)?,
            ts: posted.ts,
        })
    }

    fn chunks<'t>(&self, text: &'t str) -> Vec<&'t str> {
        chunk_utf16(text, TEXT_CHUNK_LIMIT)
    }
}

impl EditText<SlackTarget> for SlackOutbound {
    type Edited = SlackTs;

    async fn edit_text(&self, _to: SlackTarget, sent: &SlackMessage, text: &str) -> Result<Self::Edited, Self::Error> {
        let updated: PostedWire = self
            .call(
                "chat.update",
                Limit::Update,
                &UpdateWire {
                    channel: sent.channel.as_str(),
                    ts: sent.ts,
                    text: escape(text),
                },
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
