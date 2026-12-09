#[cfg(test)]
mod tests;

use crate::constants::{DEFAULT_INBOUND_SUBJECT, PLATFORM};
use channel_acp_port::{BridgeSettings, SettingsError, non_blank_var};
use trogon_std::env::ReadEnv;

/// The shared settings plus the one thing only Discord's consumers read.
pub struct DiscordConfig {
    pub settings: BridgeSettings,
    /// Subject of `MESSAGE_CREATE` events on the inbound stream: the gateway's
    /// Discord subject prefix plus `.message_create`. The stream carries every
    /// gateway event, so the consumer filters on this.
    pub inbound_subject: String,
}

impl DiscordConfig {
    pub fn from_env<E: ReadEnv>(env: &E) -> Result<Self, SettingsError> {
        Ok(Self {
            settings: BridgeSettings::from_env(env, &PLATFORM)?,
            inbound_subject: non_blank_var(env, "DISCORD_INBOUND_SUBJECT")
                .unwrap_or_else(|| DEFAULT_INBOUND_SUBJECT.to_string()),
        })
    }
}
