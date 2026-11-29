#[cfg(test)]
mod tests;

use crate::constants::{PLATFORM, SLACK_API};
use channel_acp_port::{BridgeSettings, SettingsError, non_blank_var};
use trogon_std::env::ReadEnv;

/// The shared settings plus the one thing only a Slack bridge reads.
pub struct BridgeConfig {
    pub settings: BridgeSettings,
    /// What the consumer reads: `{prefix}.event.>` under the gateway
    /// integration's subject prefix (`slack-{id}`, `SLACK_INBOUND_SUBJECT_PREFIX`),
    /// so interactions, slash commands and the gateway's own notices on the
    /// same stream never reach the bridge.
    pub inbound_filter: String,
    /// The Web API root (`SLACK_API_BASE_URL`).
    pub api_base: String,
}

impl BridgeConfig {
    pub fn from_env<E: ReadEnv>(env: &E) -> Result<Self, SettingsError> {
        Ok(Self {
            settings: BridgeSettings::from_env(env, &PLATFORM)?,
            inbound_filter: format!(
                "{}.event.>",
                non_blank_var(env, "SLACK_INBOUND_SUBJECT_PREFIX")
                    .as_deref()
                    .unwrap_or("slack-primary")
            ),
            api_base: non_blank_var(env, "SLACK_API_BASE_URL").unwrap_or_else(|| SLACK_API.to_string()),
        })
    }
}
