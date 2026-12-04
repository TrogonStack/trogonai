#[cfg(test)]
mod tests;

use std::num::NonZeroU64;
use std::path::PathBuf;
use std::time::Duration;

use confique::{Config, File, Layer as _};
use trogon_channel::media_tool::{ENV_CHANNEL_PREFIX, ENV_MEDIA_ACCOUNT, ENV_MEDIA_CONFIG};
use trogon_channel::{ChannelAccount, ChannelAccountError};
use trogon_nats::NatsConfig;
use trogon_service_config::{NatsArgs, NatsArgsError, NatsConfigSection, resolve_nats};
use trogon_std::env::{ReadEnv, non_blank_var};

/// What the tool server runs with. Whose files it may open comes from the
/// bridge that opened the session; everything the operator decides, NATS and
/// its credentials included, comes from the settings file the session names.
#[derive(Debug)]
pub struct Settings {
    pub nats: NatsConfig,
    pub prefix: String,
    pub account: ChannelAccount,
    pub wait: Duration,
    pub max_inline_bytes: u64,
}

/// The operator's settings file. The environment stands in for none of it: the
/// agent that launches the tool passes on whatever it sees fit of its own, and
/// its NATS account is not the tool's.
#[derive(Debug, Config)]
struct SettingsFile {
    #[config(nested)]
    nats: NatsConfigSection,
    /// How long a call waits for the downloader: long enough for a 20 MB file
    /// on a slow link, short enough that an agent is not left hanging on a
    /// downloader that is down.
    #[config(default = 30)]
    wait_secs: NonZeroU64,
    /// The largest file handed back inline. A model reads images up to about
    /// this size; larger files are reported, not sent.
    #[config(default = 5_242_880)]
    max_inline_bytes: NonZeroU64,
}

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("{ENV_CHANNEL_PREFIX} is not set")]
    MissingPrefix,
    #[error("{ENV_MEDIA_ACCOUNT} is not set")]
    MissingAccount,
    #[error("{ENV_MEDIA_ACCOUNT} is not a channel account")]
    Account(#[source] ChannelAccountError),
    #[error("{ENV_MEDIA_CONFIG} is not set")]
    MissingConfig,
    #[error("the settings file {ENV_MEDIA_CONFIG} names cannot be used")]
    File(#[source] confique::Error),
    #[error(transparent)]
    Nats(#[from] NatsArgsError),
}

impl Settings {
    pub fn load<E: ReadEnv>(env: &E) -> Result<Self, SettingsError> {
        let var = |key: &str| non_blank_var(env, key);
        let prefix = var(ENV_CHANNEL_PREFIX).ok_or(SettingsError::MissingPrefix)?;
        let raw = var(ENV_MEDIA_ACCOUNT).ok_or(SettingsError::MissingAccount)?;
        let account = raw.parse::<ChannelAccount>().map_err(SettingsError::Account)?;
        let path = var(ENV_MEDIA_CONFIG).ok_or(SettingsError::MissingConfig)?;
        let file = SettingsFile::read(path.into()).map_err(SettingsError::File)?;
        Ok(Self {
            nats: resolve_nats(&file.nats, &NatsArgs::default(), env)?,
            prefix,
            account,
            wait: Duration::from_secs(file.wait_secs.get()),
            max_inline_bytes: file.max_inline_bytes.get(),
        })
    }
}

impl SettingsFile {
    /// Read from the file alone, which must exist: a missing one would
    /// otherwise read as NATS on this host without credentials.
    fn read(path: PathBuf) -> Result<Self, confique::Error> {
        let layer: <Self as Config>::Layer = File::new(path)?.required().load()?;
        Self::from_layer(layer.with_fallback(<Self as Config>::Layer::default_values()))
    }
}
