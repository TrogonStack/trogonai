#[cfg(test)]
mod tests;

use crate::constants::{DEFAULT_SUBJECT_PREFIX, PLATFORM, SLACK_API, SLACK_FILES};
use channel_acp_port::{BridgeSettings, SettingsError, non_blank_var};
use trogon_std::env::ReadEnv;

/// The shared settings plus what only Slack's consumers read.
pub struct SlackConfig {
    pub settings: BridgeSettings,
    /// The gateway integration's subject prefix (`slack-{id}`,
    /// `SLACK_INBOUND_SUBJECT_PREFIX`).
    subject_prefix: String,
    /// The Web API root (`SLACK_API_BASE_URL`).
    pub api_base: String,
    /// Where Slack serves the files in its messages (`SLACK_FILES_BASE_URL`).
    /// The bot token is sent to no other host for a file.
    pub files_base: String,
}

impl SlackConfig {
    pub fn from_env<E: ReadEnv>(env: &E) -> Result<Self, SettingsError> {
        Ok(Self {
            settings: BridgeSettings::from_env(env, &PLATFORM)?,
            subject_prefix: non_blank_var(env, "SLACK_INBOUND_SUBJECT_PREFIX")
                .unwrap_or_else(|| DEFAULT_SUBJECT_PREFIX.to_string()),
            api_base: non_blank_var(env, "SLACK_API_BASE_URL").unwrap_or_else(|| SLACK_API.to_string()),
            files_base: non_blank_var(env, "SLACK_FILES_BASE_URL").unwrap_or_else(|| SLACK_FILES.to_string()),
        })
    }

    /// Events API events on the inbound stream, which carry every message.
    /// Interactions and the gateway's own notices share the stream.
    pub fn events_subject(&self) -> String {
        format!("{}.event.>", self.subject_prefix)
    }

    /// Slash commands on the inbound stream.
    pub fn commands_subject(&self) -> String {
        format!("{}.command.>", self.subject_prefix)
    }

    /// The gateway's requests for a slash command's immediate answer.
    pub fn command_answers_subject(&self) -> String {
        format!("{}.respond.command.>", self.subject_prefix)
    }
}
