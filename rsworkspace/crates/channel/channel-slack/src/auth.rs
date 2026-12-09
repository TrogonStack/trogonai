#[cfg(test)]
mod tests;

use channel_acp_port::BotToken;
use serde::{Deserialize, Serialize};
use trogon_channel::{EndpointError, PlatformUserId};

/// Why the bot could not be identified.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("request to Slack failed")]
    Http(#[from] reqwest::Error),
    #[error("Slack refused auth.test: {0}")]
    Refused(String),
    #[error("Slack's answer to auth.test was not what it documents")]
    Body(#[source] serde_json::Error),
    #[error("Slack named this bot with an id that cannot be an endpoint")]
    BotId(#[source] EndpointError),
}

/// The body of a call that takes no arguments, such as `auth.test`.
#[derive(Serialize)]
struct EmptyWire {}

#[derive(Deserialize)]
struct AuthTestWire {
    ok: bool,
    error: Option<String>,
    user_id: Option<String>,
}

/// The bot's own user id, as `auth.test` at `api_base` reports it for `token`:
/// what its mentions name, and what its own messages are sent as.
pub async fn identify_bot(
    http: &reqwest::Client,
    api_base: &str,
    token: &BotToken,
) -> Result<PlatformUserId, AuthError> {
    let bytes = http
        .post(format!("{api_base}/auth.test"))
        .bearer_auth(token.as_str())
        .json(&EmptyWire {})
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    let auth: AuthTestWire = serde_json::from_slice(&bytes).map_err(AuthError::Body)?;
    match (auth.ok, auth.user_id) {
        (true, Some(user)) => PlatformUserId::new(user).map_err(AuthError::BotId),
        (true, None) => Err(AuthError::Refused("no user_id in the answer".to_string())),
        (false, _) => Err(AuthError::Refused(auth.error.unwrap_or_else(|| "unknown".to_string()))),
    }
}
