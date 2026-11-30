//! What every bridge reads from its environment. The variables are the same on
//! every platform apart from their prefix (`TELEGRAM_BOT_TOKEN`,
//! `DISCORD_BOT_TOKEN`), so the reading, the defaults and the reasons for each
//! refusal live here once; a bridge names its [`Platform`] and reads only what
//! is truly its own.

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::time::Duration;

use acp_nats::{AcpPrefix, AcpPrefixError, NatsConfig};
use trogon_channel::media_tool::{ENV_CHANNEL_PREFIX, ENV_MEDIA_CONFIG};
use trogon_channel::{
    AgentId, ChannelAccount, CommandTriggerError, CommandTriggers, EndpointError, SafeToken, SafeTokenError,
};
use trogon_nats::jetstream::ClaimBucket;
use trogon_std::env::ReadEnv;

use crate::bot_token::{BlankBotTokenError, BotToken};
use crate::constants::ENV_MEDIA_COMMAND;
use crate::group_admission::{GroupAdmission, GroupAdmissionError};
use crate::media_tool::{MediaTool, MediaToolError};
use crate::thread_idle_ttl::ThreadIdleTtl;
use crate::turn_limit::TurnLimit;

/// How a platform writes the user ids a deployment seeds as principals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserIdFormat {
    /// A signed integer (Telegram).
    Signed,
    /// An unsigned integer (Discord's snowflakes).
    Unsigned,
    /// An opaque token such as Slack's `U0123ABCD`, accepted as long as it can
    /// be part of an endpoint.
    Token,
}

/// Why a seeded user id is not one in its platform's format.
#[derive(Debug, thiserror::Error)]
pub enum SeedUserError {
    #[error(transparent)]
    Number(#[from] std::num::ParseIntError),
    #[error(transparent)]
    Token(#[from] SafeTokenError),
}

/// The platform a bridge serves, as far as its configuration is concerned.
#[derive(Debug, Clone, Copy)]
pub struct Platform {
    /// The channel token of every endpoint the bridge builds, and the prefix of
    /// every principal it seeds. It names the platform, never the process.
    pub channel: &'static str,
    /// How the platform is named to an operator, in boot failures.
    pub name: &'static str,
    /// The prefix of the platform's own variables, such as `TELEGRAM` in
    /// `TELEGRAM_BOT_TOKEN`.
    pub env_prefix: &'static str,
    /// The stream the gateway source for this platform publishes to, unless
    /// the deployment says otherwise.
    pub default_stream: &'static str,
    pub user_ids: UserIdFormat,
}

impl Platform {
    fn var(&self, name: &str) -> String {
        format!("{}_{name}", self.env_prefix)
    }

    fn seed_var(&self) -> String {
        format!("CHANNEL_SEED_{}_USERS", self.env_prefix)
    }

    fn parse_user(&self, entry: &str) -> Result<SafeToken, SeedUserError> {
        Ok(match self.user_ids {
            UserIdFormat::Signed => SafeToken::from(entry.parse::<i64>()?),
            UserIdFormat::Unsigned => SafeToken::from(entry.parse::<u64>()?),
            UserIdFormat::Token => SafeToken::new(entry)?,
        })
    }
}

/// Re-exported so every bridge reads its variables the same way: blank is
/// absent, for the reason [`BotToken`] gives.
pub use trogon_std::env::non_blank_var;

/// Why the environment did not describe a bridge.
///
/// One variant per variable that can be wrong, each keeping the error that
/// rejected it. A boot failure is read by an operator who has to go and edit
/// something, so the variant names the variable and the source says what was
/// unacceptable about the value.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("{var} is unset or blank")]
    BotToken {
        var: String,
        #[source]
        source: BlankBotTokenError,
    },
    #[error("{var} is not usable as the account half of an endpoint")]
    BotAccount {
        var: String,
        #[source]
        source: EndpointError,
    },
    #[error("CHANNEL_AGENT_ID is not a usable agent id")]
    AgentId(#[source] EndpointError),
    #[error("{var} contains an entry that is not a {platform} user id: {entry:?}")]
    SeedUser {
        var: String,
        platform: &'static str,
        entry: String,
        #[source]
        source: SeedUserError,
    },
    #[error("CHANNEL_THREAD_IDLE_HOURS is not a positive number of hours")]
    ThreadIdle(#[source] std::num::ParseIntError),
    #[error("CHANNEL_GROUP_ADMISSION is not a known policy")]
    GroupAdmission(#[from] GroupAdmissionError),
    #[error("CHANNEL_MAX_CONCURRENT_TURNS is not a positive number of turns")]
    TurnLimit(#[source] std::num::ParseIntError),
    #[error("CHANNEL_NEW_SESSION_TRIGGERS is not a usable trigger list")]
    CommandTriggers(#[from] CommandTriggerError),
    #[error("{} is not a usable ACP prefix", acp_nats::ENV_ACP_PREFIX)]
    AcpPrefix(#[from] AcpPrefixError),
    #[error(transparent)]
    MediaTool(#[from] MediaToolError),
}

/// Everything a bridge is configured with that does not depend on its platform.
pub struct BridgeSettings {
    pub acp: acp_nats::Config,
    /// How long to wait for NATS at boot.
    pub nats_connect_timeout: Duration,
    /// Environment/tenant token for KV buckets and the durable consumer name.
    pub channel_prefix: String,
    /// JetStream stream the trogon-gateway source for this platform provisions.
    pub inbound_stream: String,
    /// Object-store bucket the gateway offloads oversized bodies to. Reading it
    /// is not optional: a message over the NATS max payload arrives as an empty
    /// body plus claim headers, and the bytes are only in the bucket.
    ///
    /// Deliberately not configurable. The gateway provisions and publishes to
    /// [`ClaimBucket::default`] unconditionally and stamps that name into every
    /// claim's headers, so any other value here can only be wrong: the bucket
    /// would be missing at boot, or present and rejected as a `BucketMismatch`
    /// when a real claim arrives. A shared constant is what keeps the publisher
    /// and the resolver in agreement; an env knob on one side cannot.
    pub claim_bucket: ClaimBucket,
    pub bot_token: BotToken,
    /// Which bot account on the platform this process is, as the endpoint half
    /// every message's endpoint is built from. A value object rather than the
    /// string it was read from because an account that cannot be an endpoint
    /// token can name no endpoint at all: the bridge would resolve no principal
    /// for any message, ack every one of them, and answer nobody while looking
    /// healthy.
    pub account: ChannelAccount,
    /// Agent every new conversation binds to; the routing policy is one agent.
    /// Checked here for the same reason as the account: it is written into every
    /// conversation this bridge creates, so a value that is not an id fails on
    /// the first message of every conversation rather than at boot.
    pub agent_id: AgentId,
    /// Workspace the agent roots its sessions in; agent configuration, never
    /// a channel concern (see the architecture doc).
    pub agent_cwd: PathBuf,
    /// Platform user ids seeded as principals at startup, each recognized in
    /// its direct messages with the bot. Bootstrap only; ongoing administration
    /// mutates the KV buckets out of band.
    pub seed_users: Vec<SafeToken>,
    /// How many turns run at once across every chat
    /// (`CHANNEL_MAX_CONCURRENT_TURNS`).
    pub turn_limit: TurnLimit,
    /// Who may open a group chat the bridge has no principal for
    /// (`CHANNEL_GROUP_ADMISSION`).
    pub group_admission: GroupAdmission,
    /// How long a thread's conversation may stay quiet before it is forgotten
    /// (`CHANNEL_THREAD_IDLE_HOURS`).
    pub thread_idle: ThreadIdleTtl,
    /// Message text the bridge answers to itself. Configurable so a deployment
    /// can move out of the way of an agent that advertises the same triggers,
    /// or set none at all to forward everything.
    pub command_triggers: CommandTriggers,
    /// The tool server every session is offered for opening files the user
    /// sent (`CHANNEL_MEDIA_MCP_COMMAND`, `CHANNEL_MEDIA_MCP_CONFIG`). Unset,
    /// sessions get no tools and attachments are only announced.
    pub media_tool: Option<MediaTool>,
}

impl BridgeSettings {
    pub fn from_env<E: ReadEnv>(env: &E, platform: &Platform) -> Result<Self, SettingsError> {
        let token_var = platform.var("BOT_TOKEN");
        let bot_token = BotToken::new(env.var(&token_var).unwrap_or_default())
            .map_err(|source| SettingsError::BotToken { var: token_var, source })?;

        let channel_prefix = non_blank_var(env, ENV_CHANNEL_PREFIX).unwrap_or_else(|| "prod".to_string());
        let inbound_stream =
            non_blank_var(env, &platform.var("INBOUND_STREAM")).unwrap_or_else(|| platform.default_stream.to_string());
        let account_var = platform.var("BOT_ACCOUNT");
        let bot_account = non_blank_var(env, &account_var).unwrap_or_else(|| "bot".to_string());
        let account =
            ChannelAccount::new(platform.channel, bot_account).map_err(|source| SettingsError::BotAccount {
                var: account_var,
                source,
            })?;
        let agent_id = non_blank_var(env, "CHANNEL_AGENT_ID").unwrap_or_else(|| "default".to_string());
        let agent_id = AgentId::new(agent_id).map_err(SettingsError::AgentId)?;
        let agent_cwd = non_blank_var(env, "CHANNEL_AGENT_CWD").map_or_else(std::env::temp_dir, PathBuf::from);

        let seed_var = platform.seed_var();
        let seed_users = match non_blank_var(env, &seed_var) {
            Some(raw) => raw
                .split(',')
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .map(|entry| {
                    platform.parse_user(entry).map_err(|source| SettingsError::SeedUser {
                        var: seed_var.clone(),
                        platform: platform.name,
                        entry: entry.to_string(),
                        source,
                    })
                })
                .collect::<Result<Vec<_>, _>>()?,
            None => Vec::new(),
        };

        let thread_idle = match non_blank_var(env, "CHANNEL_THREAD_IDLE_HOURS") {
            Some(raw) => raw.parse().map_err(SettingsError::ThreadIdle)?,
            None => ThreadIdleTtl::default(),
        };
        let group_admission = match non_blank_var(env, "CHANNEL_GROUP_ADMISSION") {
            Some(raw) => raw.parse()?,
            None => GroupAdmission::default(),
        };
        let turn_limit = match non_blank_var(env, "CHANNEL_MAX_CONCURRENT_TURNS") {
            Some(raw) => raw.parse().map_err(SettingsError::TurnLimit)?,
            None => TurnLimit::default(),
        };

        // Read directly rather than through `non_blank_var`: this is the one
        // setting where blank is a value rather than an omission. An empty
        // trigger list means "recognize nothing, forward everything", which a
        // deployment can only ask for by setting the variable to empty.
        let command_triggers = match env.var("CHANNEL_NEW_SESSION_TRIGGERS") {
            Ok(raw) => CommandTriggers::new(
                raw.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
            )?,
            Err(_) => CommandTriggers::default(),
        };

        let media_tool = match non_blank_var(env, ENV_MEDIA_COMMAND) {
            Some(command) => {
                let config = non_blank_var(env, ENV_MEDIA_CONFIG).ok_or(MediaToolError::MissingConfig)?;
                Some(MediaTool::new(command, config)?)
            }
            None => None,
        };

        let raw_prefix =
            non_blank_var(env, acp_nats::ENV_ACP_PREFIX).unwrap_or_else(|| acp_nats::DEFAULT_ACP_PREFIX.to_string());
        let acp_prefix = AcpPrefix::new(raw_prefix)?;
        let acp = acp_nats::Config::with_prefix(acp_prefix, NatsConfig::from_env(env));

        Ok(Self {
            acp,
            nats_connect_timeout: acp_nats::nats_connect_timeout(env),
            channel_prefix,
            inbound_stream,
            claim_bucket: ClaimBucket::default(),
            bot_token,
            account,
            agent_id,
            agent_cwd,
            seed_users,
            turn_limit,
            group_admission,
            thread_idle,
            command_triggers,
            media_tool,
        })
    }
}
