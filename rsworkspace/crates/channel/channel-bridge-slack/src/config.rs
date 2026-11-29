#[cfg(test)]
mod tests;

use crate::constants::{DEFAULT_SUBJECT_PREFIX, PLATFORM};
use channel_acp_port::{BridgeSettings, SettingsError, non_blank_var};
use trogon_std::env::ReadEnv;

/// The shared settings plus the one thing only a Slack bridge reads.
pub struct BridgeConfig {
    pub settings: BridgeSettings,
    /// The gateway integration's subject prefix, `slack-{id}`. The consumer
    /// reads only `{prefix}.event.>`, so interactions, slash commands and the
    /// gateway's own notices on the same stream never reach the bridge.
    pub subject_prefix: String,
}

impl BridgeConfig {
    pub fn from_env<E: ReadEnv>(env: &E) -> Result<Self, SettingsError> {
        Ok(Self {
            settings: BridgeSettings::from_env(env, &PLATFORM)?,
            subject_prefix: non_blank_var(env, "SLACK_INBOUND_SUBJECT_PREFIX")
                .unwrap_or_else(|| DEFAULT_SUBJECT_PREFIX.to_string()),
        })
    }

    /// The subjects the bridge consumes: every Events API event.
    pub fn inbound_filter(&self) -> String {
        format!("{}.event.>", self.subject_prefix)
    }
}
