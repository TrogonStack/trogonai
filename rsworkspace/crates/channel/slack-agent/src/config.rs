use slack_types::events::SlackSuggestedPrompt;
use std::collections::HashMap;
use std::path::Path;
use trogon_nats::NatsConfig;
use trogon_std::env::ReadEnv;
use trogon_std::fs::ReadFile;

/// Controls who is allowed to send the bot direct messages.
#[derive(Debug, Clone, PartialEq)]
pub enum DmPolicy {
    /// Any Slack user may DM the bot (default).
    Open,
    /// All DMs are silently ignored.
    Disabled,
    /// New users must be approved via pairing code before chatting.
    Pairing,
}

impl DmPolicy {
    pub fn from_str(s: &str) -> Self {
        match s {
            "disabled" => Self::Disabled,
            "pairing" => Self::Pairing,
            _ => Self::Open,
        }
    }
}

/// How the agent threads replies.
#[derive(Debug, Clone, PartialEq)]
pub enum ReplyToMode {
    /// Never thread replies.
    Off,
    /// Thread only the first reply; subsequent replies continue in that thread.
    First,
    /// Always thread replies to the original message.
    All,
}

impl ReplyToMode {
    pub fn from_str(s: &str) -> Self {
        match s {
            "first" => Self::First,
            "all" => Self::All,
            _ => Self::Off,
        }
    }
}

/// A predefined option for the slash command argument menu.
#[derive(Debug, Clone)]
pub struct SlashCommandOption {
    /// Button label / select menu text shown to the user.
    pub label: String,
    /// Text payload dispatched when the user selects this option.
    pub payload: String,
}

/// Controls how responses are streamed to Slack.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamMode {
    /// Stream response incrementally as Claude generates it (default).
    Partial,
    /// Wait for the full Claude response, then post as a single message (no live updates, but
    /// a stream.start placeholder is shown while processing).
    Block,
    /// Skip streaming entirely — call Claude and post the complete response via chat.postMessage.
    Off,
}

impl StreamMode {
    pub fn from_str(s: &str) -> Self {
        match s {
            "block" => Self::Block,
            "off" => Self::Off,
            _ => Self::Partial,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SlackAgentConfig {
    pub nats: NatsConfig,
    /// Controls threading behaviour. Read from SLACK_REPLY_TO_MODE env var.
    /// Values: "off" (default), "first", "all".
    pub reply_to_mode: ReplyToMode,
    /// Emoji shortcode (without colons) to add while processing a message,
    /// removed once a response is published. Mirrors OpenClaw `ackReaction`.
    /// Example: "eyes". Leave unset to disable.
    pub ack_reaction: Option<String>,

    // ── LLM provider ──────────────────────────────────────────────────────
    /// LLM provider to route requests to via NATS.
    /// Determines the NATS subject: `llm.request.prompt.{provider}`.
    /// Env: `LLM_PROVIDER`. Default: `"anthropic"`.
    /// Supported values: `"anthropic"`, `"openai"`, `"gemini"`, `"deepseek"`.
    pub llm_provider: String,

    // ── Claude / Anthropic ────────────────────────────────────────────────
    /// Claude model ID. Default: "claude-sonnet-4-6".
    pub claude_model: String,
    /// Maximum output tokens per response. Default: 8192.
    pub claude_max_tokens: u32,
    /// Optional system prompt injected at the start of every conversation.
    pub claude_system_prompt: Option<String>,
    /// Path to a file whose contents become the system prompt.
    /// Takes precedence over `claude_system_prompt` when both are set.
    pub claude_system_prompt_file: Option<String>,
    /// Maximum conversation history messages retained per session. Default: 40.
    pub claude_max_history: usize,
    /// Maximum total character count of message content kept in history.
    /// `0` = disabled. Characters are used as a token proxy (chars ÷ 4 ≈ tokens).
    /// Read from `CLAUDE_MAX_HISTORY_CHARS`. Default: 0 (disabled).
    pub claude_max_history_chars: usize,

    // ── Infra ─────────────────────────────────────────────────────────────
    /// Port for the HTTP health check endpoint. Default: 8081.
    pub health_port: u16,
    /// Optional message posted to a channel when a new member joins.
    /// Controlled by SLACK_WELCOME_MESSAGE env var.
    pub welcome_message: Option<String>,

    // ── Access control ────────────────────────────────────────────────────────
    /// Controls who is allowed to DM the bot. Read from SLACK_DM_POLICY env var.
    /// Values: "open" (default), "disabled".
    pub dm_policy: DmPolicy,
    /// When non-empty, only messages from these channel IDs are processed.
    /// DMs bypass this check. Read from SLACK_CHANNEL_ALLOWLIST env var as a
    /// comma-separated list of channel IDs.
    pub channel_allowlist: Vec<String>,
    /// When non-empty, only messages from these user IDs are processed.
    /// Comma-separated list from SLACK_USER_ALLOWLIST.
    pub user_allowlist: Vec<String>,
    /// Messages from these user IDs are silently ignored.
    /// Comma-separated list from SLACK_USER_BLOCKLIST.
    pub user_blocklist: Vec<String>,

    // ── Per-chat-type reply mode overrides ────────────────────────────────────
    /// When set, overrides reply_to_mode for DM sessions.
    pub reply_to_mode_dm: Option<ReplyToMode>,
    /// When set, overrides reply_to_mode for group sessions.
    pub reply_to_mode_group: Option<ReplyToMode>,

    // ── Thread history ────────────────────────────────────────────────────────
    /// Number of messages to load from the parent session when a new thread
    /// starts. Default: 0 (disabled). Mirrors OpenClaw thread.initialHistoryLimit.
    pub thread_initial_history_limit: usize,

    // ── Bot message filtering ─────────────────────────────────────────────────
    /// When true, messages from other bots are processed. Default: false.
    #[allow(dead_code)]
    pub allow_bots: bool,

    // ── Rate limiting ─────────────────────────────────────────────────────────
    /// Max messages per user per minute. 0 = disabled (default).
    /// Configurable via SLACK_USER_RATE_LIMIT.
    pub user_rate_limit: u32,

    // ── Debouncing ────────────────────────────────────────────────────────────
    /// Debounce window in milliseconds. 0 = disabled (default).
    /// When enabled, if a user sends multiple messages within this window,
    /// only the last one is processed. Configurable via SLACK_DEBOUNCE_MS.
    pub debounce_ms: u64,

    // ── Per-channel system prompts ────────────────────────────────────────────
    /// Per-channel system prompt overrides. When a message arrives on a channel
    /// that has an entry here, this prompt replaces `base_system_prompt` for that
    /// request. Read from `CHANNEL_SYSTEM_PROMPTS` env var as:
    /// `C123=prompt text,C456=other prompt`.
    pub channel_system_prompts: HashMap<String, String>,

    // ── Reaction notifications ────────────────────────────────────────────────
    /// When true, publish acknowledgment messages on thumbsup/thumbsdown reactions.
    /// Read from SLACK_REACTION_NOTIFICATIONS env var. Default: false.
    pub reaction_notifications: bool,

    /// Number of retry attempts on transient Claude API errors. 0 = no retries.
    /// Clamped to 0..=5. Default: 3.
    pub claude_retry_attempts: u32,

    /// The bot's own Slack user ID (e.g. "U01234ABCDE"). When set and
    /// `reaction_notifications` is true, acks are only sent for reactions on
    /// the bot's own messages. Read from SLACK_BOT_USER_ID.
    pub bot_user_id: Option<String>,

    /// Maximum concurrent Claude API calls. 0 = unlimited (default).
    /// Read from SLACK_MAX_CONCURRENT_SESSIONS.
    pub max_concurrent_sessions: u32,

    /// Number of recent channel messages to fetch from Slack when a session starts
    /// with no history. 0 = disabled (default). Read from SLACK_SEED_HISTORY_ON_START.
    pub slack_seed_history_on_start: usize,

    /// Channels where the typing indicator (setStatus) is suppressed.
    /// Read from SLACK_NO_TYPING_CHANNELS as a comma-separated list of channel IDs.
    pub no_typing_channels: std::collections::HashSet<String>,

    /// When set, DM sessions share conversation history with this channel.
    /// DMs use the paired channel's session_key instead of their own.
    /// Read from SLACK_DM_PAIR_CHANNEL (a single channel ID, e.g. "C01234ABCDE").
    pub dm_pair_channel: Option<String>,

    /// When set, responses longer than this many characters are uploaded as a
    /// Markdown file instead of sent as inline text. 0 / unset = disabled.
    /// Read from SLACK_UPLOAD_THRESHOLD_CHARS.
    pub upload_threshold_chars: Option<usize>,

    /// Suggested prompts to show in the Slack assistant thread UI.
    /// Parsed from SLACK_SUGGESTED_PROMPTS as "Title1:Message1,Title2:Message2".
    /// Empty or missing = no suggested prompts.
    pub suggested_prompts: Vec<SlackSuggestedPrompt>,

    // ── History scope ─────────────────────────────────────────────────────────
    /// History scope for thread messages. "thread" uses thread history (default),
    /// "parent" uses the parent channel history. Read from SLACK_HISTORY_SCOPE.
    pub history_scope_parent: bool,

    // ── Inherit parent session ────────────────────────────────────────────────
    /// When true, new thread sessions are seeded with the parent channel's history.
    /// Read from SLACK_INHERIT_PARENT (default: false).
    pub inherit_parent: bool,

    // ── Per-chat-type reply mode for channel ──────────────────────────────────
    /// Reply threading mode override for channel messages (not DM or group).
    /// Read from SLACK_REPLY_TO_MODE_CHANNEL.
    pub reply_to_mode_channel: Option<ReplyToMode>,

    // ── Per-channel user allowlists ───────────────────────────────────────────
    /// Per-channel user allowlists. Format: CHANNEL_USER_ALLOWLISTS=C123:U1,U2;C456:U3
    /// If a channel has an entry, only those users can interact in that channel.
    pub channel_user_allowlists: HashMap<String, Vec<String>>,

    // ── Action feature flags ──────────────────────────────────────────────────
    /// Feature flags to enable/disable action groups.
    pub actions_reactions: bool, // SLACK_ACTIONS_REACTIONS (default: true)
    pub actions_pins: bool,        // SLACK_ACTIONS_PINS (default: true)
    pub actions_member_info: bool, // SLACK_ACTIONS_MEMBER_INFO (default: true)

    // ── Slash command single-mode ─────────────────────────────────────────────
    /// If set, only process slash commands with this exact name (without leading /).
    /// E.g., "openclaw" to only respond to /openclaw. Empty/unset = respond to all.
    /// Read from SLACK_SLASH_COMMAND_NAME.
    pub slash_command_name: Option<String>,

    /// If true (default), slash command responses use response_type "ephemeral"
    /// (only visible to the invoking user). If false, responses are "in_channel".
    /// Read from SLACK_SLASH_COMMAND_EPHEMERAL (default: true).
    pub slash_command_ephemeral: bool,
    // ── DM scope ──────────────────────────────────────────────────────────────
    /// When true, all DMs share a single "main" session instead of per-user sessions.
    /// Read from SLACK_DM_SCOPE: "main" → true, anything else → false (default).
    pub dm_scope_main: bool,

    // ── Per-channel ack reaction overrides ────────────────────────────────────
    /// Per-channel ack reaction overrides. Format: CHANNEL_ACK_REACTIONS=C123:eyes,C456:wave
    /// Overrides the global ack_reaction for specific channels.
    pub channel_ack_reactions: std::collections::HashMap<String, String>,

    // ── Group DM channel filter ───────────────────────────────────────────────
    /// When set, only process group DMs (MPIMs) from these channel IDs.
    /// Read from SLACK_GROUP_DM_CHANNELS as comma-separated channel IDs.
    /// None = allow all group DMs (default).
    pub group_dm_channels: Option<std::collections::HashSet<String>>,

    // ── Slash command options ─────────────────────────────────────────────────
    /// Predefined options shown as a menu when the slash command is invoked without arguments.
    /// 1-5 options render as buttons; 6+ as a static select menu.
    /// Format: SLACK_SLASH_COMMAND_OPTIONS=Label1:payload1,Label2:payload2
    pub slash_command_options: Vec<SlashCommandOption>,

    // ── requireMention ────────────────────────────────────────────────────────────
    /// When true, the bot only responds in channels/groups when @mentioned.
    /// DMs are unaffected. Read from SLACK_REQUIRE_MENTION (default: false).
    pub require_mention: bool,

    // ── Stream mode ───────────────────────────────────────────────────────────────
    /// Controls how responses are delivered. Read from SLACK_STREAM_MODE.
    /// Values: "partial" (default, live updates), "block" (full response then finalize),
    /// "off" (no streaming, single postMessage).
    pub stream_mode: StreamMode,

    /// Optional account identifier for multi-workspace deployments.
    /// When set, all NATS subjects are namespaced as `slack.<account_id>.<rest>`.
    /// Read from SLACK_ACCOUNT_ID. Default: None (single-account, backward compatible).
    pub account_id: Option<String>,
}

impl SlackAgentConfig {
    pub fn from_env<E: ReadEnv>(env: &E) -> Self {
        let reply_to_mode = env
            .var("SLACK_REPLY_TO_MODE")
            .map(|v| ReplyToMode::from_str(&v))
            .unwrap_or(ReplyToMode::Off);

        let ack_reaction = env.var("SLACK_ACK_REACTION").ok().filter(|v| !v.is_empty());

        let llm_provider = env
            .var("LLM_PROVIDER")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "anthropic".to_string());

        let claude_model = env
            .var("CLAUDE_MODEL")
            .unwrap_or_else(|_| "claude-sonnet-4-6".to_string());

        let claude_max_tokens = env
            .var("CLAUDE_MAX_TOKENS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(8192);

        let claude_system_prompt = env.var("CLAUDE_SYSTEM_PROMPT").ok().filter(|v| !v.is_empty());

        let claude_system_prompt_file = env.var("CLAUDE_SYSTEM_PROMPT_FILE").ok().filter(|v| !v.is_empty());

        let claude_max_history = env
            .var("CLAUDE_MAX_HISTORY")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(40);

        let claude_max_history_chars = env
            .var("CLAUDE_MAX_HISTORY_CHARS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);

        let health_port = env.var("HEALTH_PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(8081);

        let welcome_message = env.var("SLACK_WELCOME_MESSAGE").ok().filter(|v| !v.is_empty());

        let dm_policy = env
            .var("SLACK_DM_POLICY")
            .map(|v| DmPolicy::from_str(&v))
            .unwrap_or(DmPolicy::Open);

        let channel_allowlist = env
            .var("SLACK_CHANNEL_ALLOWLIST")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| {
                v.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let user_allowlist = env
            .var("SLACK_USER_ALLOWLIST")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| {
                v.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let user_blocklist = env
            .var("SLACK_USER_BLOCKLIST")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| {
                v.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let reply_to_mode_dm = env
            .var("SLACK_REPLY_TO_MODE_DM")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| ReplyToMode::from_str(&v));

        let reply_to_mode_group = env
            .var("SLACK_REPLY_TO_MODE_GROUP")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| ReplyToMode::from_str(&v));

        let thread_initial_history_limit = env
            .var("THREAD_INITIAL_HISTORY_LIMIT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);

        let allow_bots = env
            .var("SLACK_ALLOW_BOTS")
            .ok()
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false);

        let user_rate_limit = env
            .var("SLACK_USER_RATE_LIMIT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);

        let debounce_ms = env
            .var("SLACK_DEBOUNCE_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);

        let channel_system_prompts = env
            .var("CHANNEL_SYSTEM_PROMPTS")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| {
                v.split(',')
                    .filter_map(|pair| {
                        let eq_pos = pair.find('=')?;
                        let channel = pair[..eq_pos].trim();
                        let prompt = pair[eq_pos + 1..].trim();
                        if channel.is_empty() || prompt.is_empty() {
                            return None;
                        }
                        Some((channel.to_string(), prompt.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();

        let reaction_notifications = env
            .var("SLACK_REACTION_NOTIFICATIONS")
            .ok()
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false);

        let claude_retry_attempts = env
            .var("CLAUDE_RETRY_ATTEMPTS")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(3)
            .min(5);

        let bot_user_id = env.var("SLACK_BOT_USER_ID").ok().filter(|v| !v.is_empty());

        let max_concurrent_sessions = env
            .var("SLACK_MAX_CONCURRENT_SESSIONS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);

        let slack_seed_history_on_start = env
            .var("SLACK_SEED_HISTORY_ON_START")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);

        let no_typing_channels = env
            .var("SLACK_NO_TYPING_CHANNELS")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| {
                v.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let dm_pair_channel = env.var("SLACK_DM_PAIR_CHANNEL").ok().filter(|v| !v.is_empty());

        let upload_threshold_chars = env
            .var("SLACK_UPLOAD_THRESHOLD_CHARS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&n| n > 0);

        let suggested_prompts = env
            .var("SLACK_SUGGESTED_PROMPTS")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| {
                v.split(',')
                    .filter_map(|entry| {
                        let colon = entry.find(':')?;
                        let title = entry[..colon].trim().to_string();
                        let message = entry[colon + 1..].trim().to_string();
                        if title.is_empty() || message.is_empty() {
                            return None;
                        }
                        Some(SlackSuggestedPrompt { title, message })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let history_scope_parent = env
            .var("SLACK_HISTORY_SCOPE")
            .ok()
            .map(|v| v == "parent")
            .unwrap_or(false);

        let inherit_parent = env
            .var("SLACK_INHERIT_PARENT")
            .ok()
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false);

        let reply_to_mode_channel = env
            .var("SLACK_REPLY_TO_MODE_CHANNEL")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| ReplyToMode::from_str(&v));

        let channel_user_allowlists = env
            .var("CHANNEL_USER_ALLOWLISTS")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| {
                v.split(';')
                    .filter_map(|entry| {
                        let colon = entry.find(':')?;
                        let channel_id = entry[..colon].trim().to_string();
                        let users_str = &entry[colon + 1..];
                        let users: Vec<String> = users_str
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                        if channel_id.is_empty() || users.is_empty() {
                            return None;
                        }
                        Some((channel_id, users))
                    })
                    .collect()
            })
            .unwrap_or_default();

        let actions_reactions = env
            .var("SLACK_ACTIONS_REACTIONS")
            .ok()
            .map(|v| v != "false" && v != "0")
            .unwrap_or(true);

        let actions_pins = env
            .var("SLACK_ACTIONS_PINS")
            .ok()
            .map(|v| v != "false" && v != "0")
            .unwrap_or(true);

        let actions_member_info = env
            .var("SLACK_ACTIONS_MEMBER_INFO")
            .ok()
            .map(|v| v != "false" && v != "0")
            .unwrap_or(true);

        let slash_command_name = env.var("SLACK_SLASH_COMMAND_NAME").ok().filter(|v| !v.is_empty());

        let slash_command_ephemeral = env
            .var("SLACK_SLASH_COMMAND_EPHEMERAL")
            .ok()
            .map(|v| v != "false" && v != "0")
            .unwrap_or(true);
        let dm_scope_main = env.var("SLACK_DM_SCOPE").ok().map(|v| v == "main").unwrap_or(false);

        let channel_ack_reactions = env
            .var("CHANNEL_ACK_REACTIONS")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| {
                v.split(',')
                    .filter_map(|entry| {
                        let colon = entry.find(':')?;
                        let channel = entry[..colon].trim().to_string();
                        let emoji = entry[colon + 1..].trim().to_string();
                        if channel.is_empty() || emoji.is_empty() {
                            return None;
                        }
                        Some((channel, emoji))
                    })
                    .collect()
            })
            .unwrap_or_default();

        let group_dm_channels = env
            .var("SLACK_GROUP_DM_CHANNELS")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| {
                v.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            });

        let slash_command_options = env
            .var("SLACK_SLASH_COMMAND_OPTIONS")
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| {
                v.split(',')
                    .filter_map(|entry| {
                        let colon = entry.find(':')?;
                        let label = entry[..colon].trim().to_string();
                        let payload = entry[colon + 1..].trim().to_string();
                        if label.is_empty() || payload.is_empty() {
                            return None;
                        }
                        Some(SlashCommandOption { label, payload })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let require_mention = env
            .var("SLACK_REQUIRE_MENTION")
            .ok()
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false);

        let stream_mode = env
            .var("SLACK_STREAM_MODE")
            .map(|v| StreamMode::from_str(&v))
            .unwrap_or(StreamMode::Partial);

        let account_id = env.var("SLACK_ACCOUNT_ID").ok().filter(|v| !v.is_empty());

        Self {
            nats: NatsConfig::from_env(env),
            reply_to_mode,
            ack_reaction,
            llm_provider,
            claude_model,
            claude_max_tokens,
            claude_system_prompt,
            claude_system_prompt_file,
            claude_max_history,
            claude_max_history_chars,
            health_port,
            welcome_message,
            dm_policy,
            channel_allowlist,
            user_allowlist,
            user_blocklist,
            reply_to_mode_dm,
            reply_to_mode_group,
            thread_initial_history_limit,
            allow_bots,
            user_rate_limit,
            debounce_ms,
            channel_system_prompts,
            reaction_notifications,
            claude_retry_attempts,
            bot_user_id,
            max_concurrent_sessions,
            slack_seed_history_on_start,
            no_typing_channels,
            dm_pair_channel,
            upload_threshold_chars,
            suggested_prompts,
            history_scope_parent,
            inherit_parent,
            reply_to_mode_channel,
            channel_user_allowlists,
            actions_reactions,
            actions_pins,
            actions_member_info,
            slash_command_name,
            slash_command_ephemeral,
            dm_scope_main,
            channel_ack_reactions,
            group_dm_channels,
            slash_command_options,
            require_mention,
            stream_mode,
            account_id,
        }
    }

    /// Resolve the effective system prompt using the given filesystem abstraction.
    ///
    /// When `claude_system_prompt_file` is set, its contents (trimmed) take
    /// precedence over `claude_system_prompt`. Falls back to `claude_system_prompt`
    /// if the file is absent or unreadable.
    pub fn resolve_system_prompt<F: ReadFile>(&self, fs: &F) -> Option<String> {
        self.claude_system_prompt_file
            .as_deref()
            .and_then(|path| fs.read_to_string(Path::new(path)).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| self.claude_system_prompt.clone())
    }
}

#[cfg(test)]
mod tests;
