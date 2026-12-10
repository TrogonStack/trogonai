use std::collections::BTreeSet;

use board_domain::board::ConnectorKey;
use board_domain::gateway_ingress::GatewayIntegration;
use serde::Deserialize;

use crate::gateway_ingress::GatewayStreamBinding;

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SlackTeamConfig {
    integration_id: String,
    team_id: String,
    connector_key: String,
    #[serde(default)]
    bot_user_id: Option<String>,
    #[serde(default)]
    bot_id: Option<String>,
}

impl SlackTeamConfig {
    pub fn new(
        integration_id: impl Into<String>,
        team_id: impl Into<String>,
        connector_key: impl Into<String>,
        bot_user_id: Option<String>,
        bot_id: Option<String>,
    ) -> Result<Self, SlackConfigError> {
        let config = Self {
            integration_id: integration_id.into(),
            team_id: team_id.into(),
            connector_key: connector_key.into(),
            bot_user_id,
            bot_id,
        };
        config.validate()?;
        Ok(config)
    }

    pub fn integration_id(&self) -> &str {
        &self.integration_id
    }

    pub fn team_id(&self) -> &str {
        &self.team_id
    }

    pub fn connector_key(&self) -> &str {
        &self.connector_key
    }

    pub fn is_bot_echo(&self, user: Option<&str>, bot_id: Option<&str>) -> bool {
        self.bot_user_id
            .as_deref()
            .is_some_and(|configured| Some(configured) == user)
            || self
                .bot_id
                .as_deref()
                .is_some_and(|configured| Some(configured) == bot_id)
    }

    fn validate(&self) -> Result<(), SlackConfigError> {
        if GatewayIntegration::new("slack", self.integration_id.clone()).is_err() {
            return Err(SlackConfigError::InvalidIntegration);
        }
        if !valid_slack_id(&self.team_id) {
            return Err(SlackConfigError::InvalidTeam);
        }
        ConnectorKey::try_from(self.connector_key.clone()).map_err(|_| SlackConfigError::InvalidConnectorKey)?;
        if self.bot_user_id.is_none() && self.bot_id.is_none() {
            return Err(SlackConfigError::MissingBotIdentity);
        }
        if self.bot_user_id.as_deref().is_some_and(|id| !valid_slack_id(id))
            || self.bot_id.as_deref().is_some_and(|id| !valid_slack_id(id))
        {
            return Err(SlackConfigError::InvalidBotIdentity);
        }
        Ok(())
    }
}

fn valid_slack_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SlackSourceConfig {
    teams: Vec<SlackTeamConfig>,
}

impl SlackSourceConfig {
    pub fn new(teams: Vec<SlackTeamConfig>) -> Result<Self, SlackConfigError> {
        let mut seen = BTreeSet::new();
        for team in &teams {
            team.validate()?;
            if !seen.insert((team.integration_id.as_str(), team.team_id.as_str())) {
                return Err(SlackConfigError::DuplicateTeam);
            }
        }
        Ok(Self { teams })
    }

    pub fn from_json(value: &str) -> Result<Self, SlackConfigError> {
        let teams: Vec<SlackTeamConfig> = serde_json::from_str(value)?;
        Self::new(teams)
    }

    pub fn team(&self, integration: &GatewayIntegration, team_id: &str) -> Option<&SlackTeamConfig> {
        if integration.source() != "slack" {
            return None;
        }
        self.teams
            .iter()
            .find(|team| team.integration_id == integration.integration_id() && team.team_id == team_id)
    }

    pub fn validate_bindings(&self, bindings: &[GatewayStreamBinding]) -> Result<(), SlackConfigError> {
        for binding in bindings
            .iter()
            .filter(|binding| binding.integration.source() == "slack")
        {
            if !self
                .teams
                .iter()
                .any(|team| team.integration_id == binding.integration.integration_id())
            {
                return Err(SlackConfigError::MissingIntegration(
                    binding.integration.integration_id().to_owned(),
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SlackConfigError {
    #[error("invalid Slack source config JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid Slack integration id")]
    InvalidIntegration,
    #[error("invalid Slack team id")]
    InvalidTeam,
    #[error("invalid Slack connector key")]
    InvalidConnectorKey,
    #[error("Slack team config requires botUserId or botId")]
    MissingBotIdentity,
    #[error("invalid Slack bot identity")]
    InvalidBotIdentity,
    #[error("duplicate Slack team config")]
    DuplicateTeam,
    #[error("Slack source config has no team for integration {0}")]
    MissingIntegration(String),
}
