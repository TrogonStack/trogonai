use std::collections::HashSet;
use trogon_nats::NatsConfig;
use trogon_std::env::ReadEnv;

use crate::constants::SLACK_TEXT_LIMIT;

#[derive(Debug, Clone)]
pub struct SlackBotConfig {
    pub bot_token: String,
    pub app_token: Option<String>,
    pub bot_user_id: Option<String>,
    pub mention_gating: bool,
    pub mention_gating_channels: HashSet<String>,
    pub no_mention_channels: HashSet<String>,
    pub mention_patterns: Vec<String>,
    pub allow_bots: bool,
    pub nats: NatsConfig,
    pub health_port: u16,
    pub slack_api_rps: f32,
    pub media_max_mb: u64,
    pub text_chunk_limit: usize,
    pub chunk_mode_newline: bool,
    pub user_token: Option<String>,
    pub account_id: Option<String>,
}

impl SlackBotConfig {
    pub fn from_env<E: ReadEnv>(env: &E) -> Result<Self, std::env::VarError> {
        let bot_token = env.var("SLACK_BOT_TOKEN")?;
        let app_token = env.var("SLACK_APP_TOKEN").ok();
        let bot_user_id = env.var("SLACK_BOT_USER_ID").ok();
        // Mention-gating mirrors OpenClaw's `requireMention` default: true.
        // Set SLACK_MENTION_GATING=false to respond to all channel messages.
        let mention_gating = env
            .var("SLACK_MENTION_GATING")
            .map(|v| v != "false" && v != "0")
            .unwrap_or(true);
        // Per-channel overrides: comma-separated channel ID lists.
        let mention_gating_channels = env
            .var("SLACK_MENTION_GATING_CHANNELS")
            .map(|v| {
                v.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let no_mention_channels = env
            .var("SLACK_NO_MENTION_CHANNELS")
            .map(|v| {
                v.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let mention_patterns = env
            .var("SLACK_MENTION_PATTERNS")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| {
                v.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let allow_bots = env
            .var("SLACK_ALLOW_BOTS")
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false);
        let nats = NatsConfig::from_env(env);
        let health_port = env.var("HEALTH_PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(8080);
        let slack_api_rps = env
            .var("SLACK_API_RPS")
            .ok()
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(1.0)
            .clamp(0.1, 50.0);
        let media_max_mb = env
            .var("SLACK_MEDIA_MAX_MB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(20);
        let text_chunk_limit = env
            .var("SLACK_TEXT_CHUNK_LIMIT")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(SLACK_TEXT_LIMIT);
        let chunk_mode_newline = env.var("SLACK_CHUNK_MODE").map(|v| v == "newline").unwrap_or(false);
        let user_token = env.var("SLACK_USER_TOKEN").ok().filter(|v| !v.is_empty());
        let account_id = env.var("SLACK_ACCOUNT_ID").ok().filter(|v| !v.is_empty());
        Ok(Self {
            bot_token,
            app_token,
            bot_user_id,
            mention_gating,
            mention_gating_channels,
            no_mention_channels,
            mention_patterns,
            allow_bots,
            nats,
            health_port,
            slack_api_rps,
            media_max_mb,
            text_chunk_limit,
            chunk_mode_newline,
            user_token,
            account_id,
        })
    }
}

#[cfg(test)]
mod tests;
