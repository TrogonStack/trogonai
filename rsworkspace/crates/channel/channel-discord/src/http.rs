use twilight_http::Client;
use twilight_http::response::DeserializeBodyError;
use twilight_model::id::Id;
use twilight_model::id::marker::UserMarker;

/// Why a Discord API call failed: the request itself, or reading back what
/// Discord answered (a sent message's id, a looked-up channel).
#[derive(Debug, thiserror::Error)]
pub enum DiscordHttpError {
    #[error(transparent)]
    Http(#[from] twilight_http::Error),
    #[error("Discord answered, but its answer could not be read")]
    Body(#[from] DeserializeBodyError),
}

/// Who the bot is, as Discord says for its token. Which messages speak to the
/// bot depends on it, so the bridge and the downloader ask rather than take it
/// as configuration, and cannot disagree with the token or each other.
pub async fn identify_bot(http: &Client) -> Result<Id<UserMarker>, DiscordHttpError> {
    Ok(http.current_user().await?.model().await?.id)
}
