#[cfg(test)]
mod tests;

use std::num::NonZeroU64;
use std::time::Duration;

use trogon_channel::media_tool::{ENV_CHANNEL_PREFIX, ENV_MEDIA_ACCOUNT};
use trogon_channel::{ChannelAccount, ChannelAccountError};
use trogon_nats::NatsConfig;
use trogon_std::env::{ReadEnv, non_blank_var};

const ENV_WAIT_SECS: &str = "CHANNEL_MEDIA_WAIT_SECS";
const ENV_MAX_INLINE_BYTES: &str = "CHANNEL_MEDIA_MAX_INLINE_BYTES";

/// How long a call waits for the downloader unless told otherwise: long enough
/// for a 20 MB file on a slow link, short enough that an agent is not left
/// hanging on a downloader that is down.
const DEFAULT_WAIT: Duration = Duration::from_secs(30);

/// The largest file handed back inline unless told otherwise. A model reads
/// images up to about this size; larger files are reported, not sent.
const DEFAULT_MAX_INLINE_BYTES: u64 = 5 * 1024 * 1024;

/// What the tool server reads from the environment the agent launches it in.
/// The account comes from the bridge that opened the session; NATS comes from
/// the agent's own environment, so no credential travels in a session request.
#[derive(Debug)]
pub struct Settings {
    pub nats: NatsConfig,
    pub prefix: String,
    pub account: ChannelAccount,
    pub wait: Duration,
    pub max_inline_bytes: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("{ENV_CHANNEL_PREFIX} is not set")]
    MissingPrefix,
    #[error("{ENV_MEDIA_ACCOUNT} is not set")]
    MissingAccount,
    #[error("{ENV_MEDIA_ACCOUNT} is not a channel account")]
    Account(#[source] ChannelAccountError),
    #[error("{ENV_WAIT_SECS} must be a positive number of seconds")]
    Wait,
    #[error("{ENV_MAX_INLINE_BYTES} must be a positive number of bytes")]
    MaxInlineBytes,
}

impl Settings {
    pub fn from_env<E: ReadEnv>(env: &E) -> Result<Self, SettingsError> {
        let var = |key: &str| non_blank_var(env, key);
        let prefix = var(ENV_CHANNEL_PREFIX).ok_or(SettingsError::MissingPrefix)?;
        let raw = var(ENV_MEDIA_ACCOUNT).ok_or(SettingsError::MissingAccount)?;
        let account = raw.parse::<ChannelAccount>().map_err(SettingsError::Account)?;
        let wait = match var(ENV_WAIT_SECS) {
            None => DEFAULT_WAIT,
            Some(raw) => Duration::from_secs(positive(&raw).ok_or(SettingsError::Wait)?),
        };
        let max_inline_bytes = match var(ENV_MAX_INLINE_BYTES) {
            None => DEFAULT_MAX_INLINE_BYTES,
            Some(raw) => positive(&raw).ok_or(SettingsError::MaxInlineBytes)?,
        };
        Ok(Self {
            nats: NatsConfig::from_env(env),
            prefix,
            account,
            wait,
            max_inline_bytes,
        })
    }
}

fn positive(raw: &str) -> Option<u64> {
    raw.parse::<NonZeroU64>().ok().map(NonZeroU64::get)
}
