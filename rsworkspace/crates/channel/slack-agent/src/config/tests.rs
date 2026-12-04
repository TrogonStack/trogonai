use super::*;
use trogon_std::env::InMemoryEnv;
use trogon_std::fs::MemFs;

#[test]
fn llm_provider_defaults_to_anthropic() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert_eq!(config.llm_provider, "anthropic");
}

#[test]
fn llm_provider_set_to_openai() {
    let env = base_env();
    env.set("LLM_PROVIDER", "openai");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.llm_provider, "openai");
}

#[test]
fn llm_provider_empty_falls_back_to_anthropic() {
    let env = base_env();
    env.set("LLM_PROVIDER", "");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.llm_provider, "anthropic");
}

#[test]
fn reply_to_mode_from_str() {
    assert_eq!(ReplyToMode::from_str("first"), ReplyToMode::First);
    assert_eq!(ReplyToMode::from_str("all"), ReplyToMode::All);
    assert_eq!(ReplyToMode::from_str("off"), ReplyToMode::Off);
    assert_eq!(ReplyToMode::from_str(""), ReplyToMode::Off);
    assert_eq!(ReplyToMode::from_str("unknown"), ReplyToMode::Off);
}

#[test]
fn from_env_defaults() {
    let env = InMemoryEnv::new();
    env.set("NATS_URL", "nats://localhost:4222");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.reply_to_mode, ReplyToMode::Off);
    assert!(config.ack_reaction.is_none());
    assert_eq!(config.claude_model, "claude-sonnet-4-6");
    assert_eq!(config.claude_max_tokens, 8192);
    assert_eq!(config.claude_max_history, 40);
    assert_eq!(config.health_port, 8081);
}

#[test]
fn from_env_custom_values() {
    let env = InMemoryEnv::new();
    env.set("NATS_URL", "nats://localhost:4222");
    env.set("SLACK_REPLY_TO_MODE", "first");
    env.set("SLACK_ACK_REACTION", "eyes");
    env.set("CLAUDE_MODEL", "claude-opus-4-6");
    env.set("CLAUDE_MAX_TOKENS", "4096");
    env.set("CLAUDE_MAX_HISTORY", "20");
    env.set("HEALTH_PORT", "9090");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.reply_to_mode, ReplyToMode::First);
    assert_eq!(config.ack_reaction.as_deref(), Some("eyes"));
    assert_eq!(config.claude_model, "claude-opus-4-6");
    assert_eq!(config.claude_max_tokens, 4096);
    assert_eq!(config.claude_max_history, 20);
    assert_eq!(config.health_port, 9090);
}

#[test]
fn system_prompt_file_takes_precedence() {
    let env = InMemoryEnv::new();
    env.set("NATS_URL", "nats://localhost:4222");
    env.set("CLAUDE_SYSTEM_PROMPT", "inline prompt");
    env.set("CLAUDE_SYSTEM_PROMPT_FILE", "/tmp/prompt.txt");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.claude_system_prompt_file.as_deref(), Some("/tmp/prompt.txt"));
    // Both are stored; main.rs resolves precedence at runtime.
    assert_eq!(config.claude_system_prompt.as_deref(), Some("inline prompt"));
}

#[test]
fn empty_system_prompt_file_treated_as_none() {
    let env = InMemoryEnv::new();
    env.set("NATS_URL", "nats://localhost:4222");
    env.set("CLAUDE_SYSTEM_PROMPT_FILE", "");
    let config = SlackAgentConfig::from_env(&env);
    assert!(config.claude_system_prompt_file.is_none());
}

#[test]
fn empty_ack_reaction_treated_as_none() {
    let env = InMemoryEnv::new();
    env.set("NATS_URL", "nats://localhost:4222");
    env.set("SLACK_ACK_REACTION", "");
    let config = SlackAgentConfig::from_env(&env);
    assert!(config.ack_reaction.is_none());
}

#[test]
fn dm_policy_defaults_to_open() {
    let env = InMemoryEnv::new();
    env.set("NATS_URL", "nats://localhost:4222");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.dm_policy, DmPolicy::Open);
}

#[test]
fn dm_policy_disabled() {
    let env = InMemoryEnv::new();
    env.set("NATS_URL", "nats://localhost:4222");
    env.set("SLACK_DM_POLICY", "disabled");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.dm_policy, DmPolicy::Disabled);
}

#[test]
fn channel_allowlist_parsed() {
    let env = InMemoryEnv::new();
    env.set("NATS_URL", "nats://localhost:4222");
    env.set("SLACK_CHANNEL_ALLOWLIST", "C1, C2, C3");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.channel_allowlist, vec!["C1", "C2", "C3"]);
}

#[test]
fn channel_allowlist_empty_by_default() {
    let env = InMemoryEnv::new();
    env.set("NATS_URL", "nats://localhost:4222");
    let config = SlackAgentConfig::from_env(&env);
    assert!(config.channel_allowlist.is_empty());
}

// ── resolve_system_prompt (MemFs) ─────────────────────────────────────────

fn base_env() -> InMemoryEnv {
    let env = InMemoryEnv::new();
    env.set("NATS_URL", "nats://localhost:4222");
    env
}

#[test]
fn resolve_prompt_reads_file_via_memfs() {
    let env = base_env();
    env.set("CLAUDE_SYSTEM_PROMPT_FILE", "/prompt.txt");
    let config = SlackAgentConfig::from_env(&env);

    let fs = MemFs::new();
    fs.insert("/prompt.txt", "You are a pirate assistant.\n  ");

    assert_eq!(
        config.resolve_system_prompt(&fs).as_deref(),
        Some("You are a pirate assistant.")
    );
}

#[test]
fn resolve_prompt_file_takes_precedence_over_inline() {
    let env = base_env();
    env.set("CLAUDE_SYSTEM_PROMPT_FILE", "/prompt.txt");
    env.set("CLAUDE_SYSTEM_PROMPT", "inline prompt");
    let config = SlackAgentConfig::from_env(&env);

    let fs = MemFs::new();
    fs.insert("/prompt.txt", "file prompt");

    assert_eq!(config.resolve_system_prompt(&fs).as_deref(), Some("file prompt"));
}

#[test]
fn resolve_prompt_falls_back_to_inline_when_file_missing() {
    let env = base_env();
    env.set("CLAUDE_SYSTEM_PROMPT_FILE", "/nonexistent.txt");
    env.set("CLAUDE_SYSTEM_PROMPT", "fallback prompt");
    let config = SlackAgentConfig::from_env(&env);

    let fs = MemFs::new();

    assert_eq!(config.resolve_system_prompt(&fs).as_deref(), Some("fallback prompt"));
}

#[test]
fn resolve_prompt_returns_none_when_neither_set() {
    let env = base_env();
    let config = SlackAgentConfig::from_env(&env);
    let fs = MemFs::new();
    assert!(config.resolve_system_prompt(&fs).is_none());
}

#[test]
fn resolve_prompt_empty_file_falls_back_to_inline() {
    let env = base_env();
    env.set("CLAUDE_SYSTEM_PROMPT_FILE", "/empty.txt");
    env.set("CLAUDE_SYSTEM_PROMPT", "inline fallback");
    let config = SlackAgentConfig::from_env(&env);

    let fs = MemFs::new();
    fs.insert("/empty.txt", "   \n  ");

    assert_eq!(config.resolve_system_prompt(&fs).as_deref(), Some("inline fallback"));
}

#[test]
fn resolve_prompt_inline_only() {
    let env = base_env();
    env.set("CLAUDE_SYSTEM_PROMPT", "You are helpful.");
    let config = SlackAgentConfig::from_env(&env);
    let fs = MemFs::new();
    assert_eq!(config.resolve_system_prompt(&fs).as_deref(), Some("You are helpful."));
}

// ── Additional InMemoryEnv config tests ───────────────────────────────────

#[test]
fn welcome_message_set() {
    let env = base_env();
    env.set("SLACK_WELCOME_MESSAGE", "Welcome!");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.welcome_message.as_deref(), Some("Welcome!"));
}

#[test]
fn welcome_message_not_set_is_none() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.welcome_message.is_none());
}

#[test]
fn empty_welcome_message_treated_as_none() {
    let env = base_env();
    env.set("SLACK_WELCOME_MESSAGE", "");
    let config = SlackAgentConfig::from_env(&env);
    assert!(config.welcome_message.is_none());
}

#[test]
fn claude_max_tokens_invalid_falls_back_to_default() {
    let env = base_env();
    env.set("CLAUDE_MAX_TOKENS", "not-a-number");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.claude_max_tokens, 8192);
}

#[test]
fn claude_max_history_invalid_falls_back_to_default() {
    let env = base_env();
    env.set("CLAUDE_MAX_HISTORY", "abc");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.claude_max_history, 40);
}

#[test]
fn health_port_invalid_falls_back_to_default() {
    let env = base_env();
    env.set("HEALTH_PORT", "not-a-port");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.health_port, 8081);
}

#[test]
fn reply_to_mode_all() {
    let env = base_env();
    env.set("SLACK_REPLY_TO_MODE", "all");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.reply_to_mode, ReplyToMode::All);
}

#[test]
fn channel_allowlist_trims_whitespace() {
    let env = base_env();
    env.set("SLACK_CHANNEL_ALLOWLIST", " C1 , C2 , C3 ");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.channel_allowlist, vec!["C1", "C2", "C3"]);
}

// ── New fields ────────────────────────────────────────────────────────────

#[test]
fn reply_to_mode_dm_defaults_to_none() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.reply_to_mode_dm.is_none());
}

#[test]
fn reply_to_mode_dm_set() {
    let env = base_env();
    env.set("SLACK_REPLY_TO_MODE_DM", "all");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.reply_to_mode_dm, Some(ReplyToMode::All));
}

#[test]
fn reply_to_mode_dm_empty_treated_as_none() {
    let env = base_env();
    env.set("SLACK_REPLY_TO_MODE_DM", "");
    let config = SlackAgentConfig::from_env(&env);
    assert!(config.reply_to_mode_dm.is_none());
}

#[test]
fn reply_to_mode_group_defaults_to_none() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.reply_to_mode_group.is_none());
}

#[test]
fn reply_to_mode_group_set() {
    let env = base_env();
    env.set("SLACK_REPLY_TO_MODE_GROUP", "first");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.reply_to_mode_group, Some(ReplyToMode::First));
}

#[test]
fn reply_to_mode_group_empty_treated_as_none() {
    let env = base_env();
    env.set("SLACK_REPLY_TO_MODE_GROUP", "");
    let config = SlackAgentConfig::from_env(&env);
    assert!(config.reply_to_mode_group.is_none());
}

#[test]
fn thread_initial_history_limit_defaults_to_zero() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert_eq!(config.thread_initial_history_limit, 0);
}

#[test]
fn thread_initial_history_limit_set() {
    let env = base_env();
    env.set("THREAD_INITIAL_HISTORY_LIMIT", "10");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.thread_initial_history_limit, 10);
}

#[test]
fn thread_initial_history_limit_invalid_falls_back_to_zero() {
    let env = base_env();
    env.set("THREAD_INITIAL_HISTORY_LIMIT", "not-a-number");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.thread_initial_history_limit, 0);
}

#[test]
fn allow_bots_defaults_to_false() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(!config.allow_bots);
}

#[test]
fn allow_bots_true_string() {
    let env = base_env();
    env.set("SLACK_ALLOW_BOTS", "true");
    let config = SlackAgentConfig::from_env(&env);
    assert!(config.allow_bots);
}

#[test]
fn allow_bots_one_string() {
    let env = base_env();
    env.set("SLACK_ALLOW_BOTS", "1");
    let config = SlackAgentConfig::from_env(&env);
    assert!(config.allow_bots);
}

#[test]
fn allow_bots_false_string() {
    let env = base_env();
    env.set("SLACK_ALLOW_BOTS", "false");
    let config = SlackAgentConfig::from_env(&env);
    assert!(!config.allow_bots);
}

// ── claude_max_history_chars ───────────────────────────────────────────────

#[test]
fn claude_max_history_chars_defaults_to_zero() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert_eq!(config.claude_max_history_chars, 0);
}

#[test]
fn claude_max_history_chars_set() {
    let env = base_env();
    env.set("CLAUDE_MAX_HISTORY_CHARS", "200000");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.claude_max_history_chars, 200_000);
}

#[test]
fn claude_max_history_chars_invalid_falls_back_to_zero() {
    let env = base_env();
    env.set("CLAUDE_MAX_HISTORY_CHARS", "not-a-number");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.claude_max_history_chars, 0);
}

#[test]
fn claude_max_history_chars_zero_explicit() {
    let env = base_env();
    env.set("CLAUDE_MAX_HISTORY_CHARS", "0");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.claude_max_history_chars, 0);
}

// ── user_rate_limit ────────────────────────────────────────────────────────

#[test]
fn user_rate_limit_defaults_to_zero() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert_eq!(config.user_rate_limit, 0);
}

#[test]
fn user_rate_limit_set_to_ten() {
    let env = base_env();
    env.set("SLACK_USER_RATE_LIMIT", "10");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.user_rate_limit, 10);
}

#[test]
fn user_rate_limit_invalid_falls_back_to_zero() {
    let env = base_env();
    env.set("SLACK_USER_RATE_LIMIT", "not-a-number");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.user_rate_limit, 0);
}

// ── debounce_ms ────────────────────────────────────────────────────────────

#[test]
fn debounce_ms_defaults_to_zero() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert_eq!(config.debounce_ms, 0);
}

#[test]
fn debounce_ms_set() {
    let env = base_env();
    env.set("SLACK_DEBOUNCE_MS", "500");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.debounce_ms, 500);
}

#[test]
fn debounce_ms_invalid_falls_back_to_zero() {
    let env = base_env();
    env.set("SLACK_DEBOUNCE_MS", "not-a-number");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.debounce_ms, 0);
}

// ── channel_system_prompts ────────────────────────────────────────────────

#[test]
fn channel_system_prompts_defaults_to_empty() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.channel_system_prompts.is_empty());
}

#[test]
fn channel_system_prompts_parsed() {
    let env = base_env();
    env.set("CHANNEL_SYSTEM_PROMPTS", "C123=You are a helper,C456=You are a coder");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(
        config.channel_system_prompts.get("C123").map(|s| s.as_str()),
        Some("You are a helper")
    );
    assert_eq!(
        config.channel_system_prompts.get("C456").map(|s| s.as_str()),
        Some("You are a coder")
    );
    assert_eq!(config.channel_system_prompts.len(), 2);
}

#[test]
fn channel_system_prompts_trims_whitespace() {
    let env = base_env();
    env.set("CHANNEL_SYSTEM_PROMPTS", " C123 = You are a helper , C456 = coder ");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(
        config.channel_system_prompts.get("C123").map(|s| s.as_str()),
        Some("You are a helper")
    );
    assert_eq!(
        config.channel_system_prompts.get("C456").map(|s| s.as_str()),
        Some("coder")
    );
}

#[test]
fn channel_system_prompts_prompt_with_equals_sign() {
    // Prompt text can contain '=' — only the FIRST '=' is the delimiter
    let env = base_env();
    env.set("CHANNEL_SYSTEM_PROMPTS", "C123=a=b=c");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(
        config.channel_system_prompts.get("C123").map(|s| s.as_str()),
        Some("a=b=c")
    );
}

// ── reaction_notifications ────────────────────────────────────────────────

#[test]
fn reaction_notifications_defaults_to_false() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(!config.reaction_notifications);
}

#[test]
fn reaction_notifications_enabled() {
    let env = base_env();
    env.set("SLACK_REACTION_NOTIFICATIONS", "true");
    let config = SlackAgentConfig::from_env(&env);
    assert!(config.reaction_notifications);

    let env2 = base_env();
    env2.set("SLACK_REACTION_NOTIFICATIONS", "1");
    let config2 = SlackAgentConfig::from_env(&env2);
    assert!(config2.reaction_notifications);
}

// ── user_allowlist ────────────────────────────────────────────────────────

#[test]
fn user_allowlist_defaults_to_empty() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.user_allowlist.is_empty());
}

#[test]
fn user_allowlist_parsed() {
    let env = base_env();
    env.set("SLACK_USER_ALLOWLIST", "U1, U2, U3");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.user_allowlist, vec!["U1", "U2", "U3"]);
}

// ── user_blocklist ────────────────────────────────────────────────────────

#[test]
fn user_blocklist_defaults_to_empty() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.user_blocklist.is_empty());
}

#[test]
fn user_blocklist_parsed() {
    let env = base_env();
    env.set("SLACK_USER_BLOCKLIST", "U4, U5");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.user_blocklist, vec!["U4", "U5"]);
}

// ── claude_retry_attempts ─────────────────────────────────────────────────

#[test]
fn claude_retry_attempts_defaults_to_three() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert_eq!(config.claude_retry_attempts, 3);
}

#[test]
fn claude_retry_attempts_set() {
    let env = base_env();
    env.set("CLAUDE_RETRY_ATTEMPTS", "2");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.claude_retry_attempts, 2);
}

#[test]
fn claude_retry_attempts_clamped_to_five() {
    let env = base_env();
    env.set("CLAUDE_RETRY_ATTEMPTS", "10");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.claude_retry_attempts, 5);
}

// ── bot_user_id ───────────────────────────────────────────────────────────

#[test]
fn bot_user_id_defaults_to_none() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.bot_user_id.is_none());
}

#[test]
fn bot_user_id_set() {
    let env = base_env();
    env.set("SLACK_BOT_USER_ID", "U01234ABCDE");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.bot_user_id.as_deref(), Some("U01234ABCDE"));
}

// ── max_concurrent_sessions ───────────────────────────────────────────────

#[test]
fn max_concurrent_sessions_defaults_to_zero() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert_eq!(config.max_concurrent_sessions, 0);
}

#[test]
fn max_concurrent_sessions_set() {
    let env = base_env();
    env.set("SLACK_MAX_CONCURRENT_SESSIONS", "5");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.max_concurrent_sessions, 5);
}

// ── slack_seed_history_on_start ───────────────────────────────────────────

#[test]
fn slack_seed_history_on_start_defaults_to_zero() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert_eq!(config.slack_seed_history_on_start, 0);
}

#[test]
fn slack_seed_history_on_start_set() {
    let env = base_env();
    env.set("SLACK_SEED_HISTORY_ON_START", "20");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.slack_seed_history_on_start, 20);
}

// ── no_typing_channels ────────────────────────────────────────────────────

#[test]
fn no_typing_channels_defaults_to_empty() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.no_typing_channels.is_empty());
}

#[test]
fn no_typing_channels_parsed() {
    let env = base_env();
    env.set("SLACK_NO_TYPING_CHANNELS", "C111, C222, C333");
    let config = SlackAgentConfig::from_env(&env);
    assert!(config.no_typing_channels.contains("C111"));
    assert!(config.no_typing_channels.contains("C222"));
    assert!(config.no_typing_channels.contains("C333"));
    assert_eq!(config.no_typing_channels.len(), 3);
}

// ── dm_pair_channel ───────────────────────────────────────────────────────

#[test]
fn dm_pair_channel_defaults_to_none() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.dm_pair_channel.is_none());
}

#[test]
fn dm_pair_channel_set() {
    let env = base_env();
    env.set("SLACK_DM_PAIR_CHANNEL", "C01234ABCDE");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.dm_pair_channel.as_deref(), Some("C01234ABCDE"));
}

// ── upload_threshold_chars ────────────────────────────────────────────────

#[test]
fn upload_threshold_defaults_to_none() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.upload_threshold_chars.is_none());
}

#[test]
fn upload_threshold_zero_is_disabled() {
    let env = base_env();
    env.set("SLACK_UPLOAD_THRESHOLD_CHARS", "0");
    let config = SlackAgentConfig::from_env(&env);
    assert!(config.upload_threshold_chars.is_none());
}

#[test]
fn upload_threshold_set() {
    let env = base_env();
    env.set("SLACK_UPLOAD_THRESHOLD_CHARS", "3000");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.upload_threshold_chars, Some(3000));
}

// ── suggested_prompts ─────────────────────────────────────────────────────

#[test]
fn suggested_prompts_defaults_to_empty() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.suggested_prompts.is_empty());
}

#[test]
fn suggested_prompts_single_entry() {
    let env = base_env();
    env.set("SLACK_SUGGESTED_PROMPTS", "Hello:Say hello");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.suggested_prompts.len(), 1);
    assert_eq!(config.suggested_prompts[0].title, "Hello");
    assert_eq!(config.suggested_prompts[0].message, "Say hello");
}

#[test]
fn suggested_prompts_multiple_entries() {
    let env = base_env();
    env.set("SLACK_SUGGESTED_PROMPTS", "Greet:Say hello,Help:What can you do?");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.suggested_prompts.len(), 2);
    assert_eq!(config.suggested_prompts[0].title, "Greet");
    assert_eq!(config.suggested_prompts[0].message, "Say hello");
    assert_eq!(config.suggested_prompts[1].title, "Help");
    assert_eq!(config.suggested_prompts[1].message, "What can you do?");
}

// ── dm_policy pairing ─────────────────────────────────────────────────────

#[test]
fn dm_policy_pairing() {
    let env = base_env();
    env.set("SLACK_DM_POLICY", "pairing");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.dm_policy, DmPolicy::Pairing);
}

// ── history_scope_parent ──────────────────────────────────────────────────

#[test]
fn history_scope_parent_defaults_to_false() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(!config.history_scope_parent);
}

#[test]
fn history_scope_parent_set_to_parent() {
    let env = base_env();
    env.set("SLACK_HISTORY_SCOPE", "parent");
    let config = SlackAgentConfig::from_env(&env);
    assert!(config.history_scope_parent);
}

#[test]
fn history_scope_thread_is_false() {
    let env = base_env();
    env.set("SLACK_HISTORY_SCOPE", "thread");
    let config = SlackAgentConfig::from_env(&env);
    assert!(!config.history_scope_parent);
}

// ── inherit_parent ────────────────────────────────────────────────────────

#[test]
fn inherit_parent_defaults_to_false() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(!config.inherit_parent);
}

#[test]
fn inherit_parent_set_true() {
    let env = base_env();
    env.set("SLACK_INHERIT_PARENT", "true");
    let config = SlackAgentConfig::from_env(&env);
    assert!(config.inherit_parent);
}

#[test]
fn inherit_parent_set_one() {
    let env = base_env();
    env.set("SLACK_INHERIT_PARENT", "1");
    let config = SlackAgentConfig::from_env(&env);
    assert!(config.inherit_parent);
}

#[test]
fn inherit_parent_set_false() {
    let env = base_env();
    env.set("SLACK_INHERIT_PARENT", "false");
    let config = SlackAgentConfig::from_env(&env);
    assert!(!config.inherit_parent);
}

// ── reply_to_mode_channel ─────────────────────────────────────────────────

#[test]
fn reply_to_mode_channel_defaults_to_none() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.reply_to_mode_channel.is_none());
}

#[test]
fn reply_to_mode_channel_set() {
    let env = base_env();
    env.set("SLACK_REPLY_TO_MODE_CHANNEL", "all");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.reply_to_mode_channel, Some(ReplyToMode::All));
}

#[test]
fn reply_to_mode_channel_empty_treated_as_none() {
    let env = base_env();
    env.set("SLACK_REPLY_TO_MODE_CHANNEL", "");
    let config = SlackAgentConfig::from_env(&env);
    assert!(config.reply_to_mode_channel.is_none());
}

// ── channel_user_allowlists ───────────────────────────────────────────────

#[test]
fn channel_user_allowlists_defaults_to_empty() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.channel_user_allowlists.is_empty());
}

#[test]
fn channel_user_allowlists_parsed() {
    let env = base_env();
    env.set("CHANNEL_USER_ALLOWLISTS", "C123:U1,U2;C456:U3");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(
        config.channel_user_allowlists.get("C123"),
        Some(&vec!["U1".to_string(), "U2".to_string()])
    );
    assert_eq!(
        config.channel_user_allowlists.get("C456"),
        Some(&vec!["U3".to_string()])
    );
}

#[test]
fn channel_user_allowlists_trims_whitespace() {
    let env = base_env();
    env.set("CHANNEL_USER_ALLOWLISTS", " C123 : U1 , U2 ; C456 : U3 ");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(
        config.channel_user_allowlists.get("C123"),
        Some(&vec!["U1".to_string(), "U2".to_string()])
    );
    assert_eq!(
        config.channel_user_allowlists.get("C456"),
        Some(&vec!["U3".to_string()])
    );
}

// ── actions_* feature flags ───────────────────────────────────────────────

#[test]
fn actions_reactions_defaults_to_true() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.actions_reactions);
}

#[test]
fn actions_reactions_disabled() {
    let env = base_env();
    env.set("SLACK_ACTIONS_REACTIONS", "false");
    let config = SlackAgentConfig::from_env(&env);
    assert!(!config.actions_reactions);
}

#[test]
fn actions_pins_defaults_to_true() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.actions_pins);
}

#[test]
fn actions_pins_disabled() {
    let env = base_env();
    env.set("SLACK_ACTIONS_PINS", "0");
    let config = SlackAgentConfig::from_env(&env);
    assert!(!config.actions_pins);
}

#[test]
fn actions_member_info_defaults_to_true() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.actions_member_info);
}

// ── slash_command_name ────────────────────────────────────────────────────

#[test]
fn slash_command_name_defaults_to_none() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.slash_command_name.is_none());
}

#[test]
fn slash_command_name_set() {
    let env = base_env();
    env.set("SLACK_SLASH_COMMAND_NAME", "openclaw");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.slash_command_name, Some("openclaw".to_string()));
}

// ── slash_command_ephemeral ───────────────────────────────────────────────

#[test]
fn slash_command_ephemeral_defaults_to_true() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.slash_command_ephemeral);
}

#[test]
fn slash_command_ephemeral_set_false() {
    let env = base_env();
    env.set("SLACK_SLASH_COMMAND_EPHEMERAL", "false");
    let config = SlackAgentConfig::from_env(&env);
    assert!(!config.slash_command_ephemeral);
}

// ── dm_scope_main ──────────────────────────────────────────────────────────

#[test]
fn dm_scope_main_defaults_to_false() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(!config.dm_scope_main);
}

#[test]
fn dm_scope_main_set_to_main() {
    let env = base_env();
    env.set("SLACK_DM_SCOPE", "main");
    let config = SlackAgentConfig::from_env(&env);
    assert!(config.dm_scope_main);
}

#[test]
fn dm_scope_main_other_value_is_false() {
    let env = base_env();
    env.set("SLACK_DM_SCOPE", "per-user");
    let config = SlackAgentConfig::from_env(&env);
    assert!(!config.dm_scope_main);
}

// ── channel_ack_reactions ──────────────────────────────────────────────────

#[test]
fn channel_ack_reactions_defaults_to_empty() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.channel_ack_reactions.is_empty());
}

#[test]
fn channel_ack_reactions_single() {
    let env = base_env();
    env.set("CHANNEL_ACK_REACTIONS", "C123:eyes");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(
        config.channel_ack_reactions.get("C123").map(|s| s.as_str()),
        Some("eyes")
    );
    assert_eq!(config.channel_ack_reactions.len(), 1);
}

#[test]
fn channel_ack_reactions_multiple() {
    let env = base_env();
    env.set("CHANNEL_ACK_REACTIONS", "C123:eyes,C456:wave");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(
        config.channel_ack_reactions.get("C123").map(|s| s.as_str()),
        Some("eyes")
    );
    assert_eq!(
        config.channel_ack_reactions.get("C456").map(|s| s.as_str()),
        Some("wave")
    );
    assert_eq!(config.channel_ack_reactions.len(), 2);
}

// ── group_dm_channels ─────────────────────────────────────────────────────

#[test]
fn group_dm_channels_defaults_to_none() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.group_dm_channels.is_none());
}

#[test]
fn group_dm_channels_set() {
    let env = base_env();
    env.set("SLACK_GROUP_DM_CHANNELS", "C111,C222");
    let config = SlackAgentConfig::from_env(&env);
    let channels = config.group_dm_channels.as_ref().expect("should be Some");
    assert!(channels.contains("C111"));
    assert!(channels.contains("C222"));
    assert_eq!(channels.len(), 2);
}

#[test]
fn group_dm_channels_empty_string_is_none() {
    let env = base_env();
    env.set("SLACK_GROUP_DM_CHANNELS", "");
    let config = SlackAgentConfig::from_env(&env);
    assert!(config.group_dm_channels.is_none());
}

// ── slash_command_options ─────────────────────────────────────────────────

#[test]
fn slash_command_options_defaults_to_empty() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(config.slash_command_options.is_empty());
}

#[test]
fn slash_command_options_single() {
    let env = base_env();
    env.set("SLACK_SLASH_COMMAND_OPTIONS", "Hello:Say hello");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.slash_command_options.len(), 1);
    assert_eq!(config.slash_command_options[0].label, "Hello");
    assert_eq!(config.slash_command_options[0].payload, "Say hello");
}

#[test]
fn slash_command_options_multiple() {
    let env = base_env();
    env.set(
        "SLACK_SLASH_COMMAND_OPTIONS",
        "Greet:Say hello,Help:What can you do?,Status:Show status",
    );
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.slash_command_options.len(), 3);
    assert_eq!(config.slash_command_options[0].label, "Greet");
    assert_eq!(config.slash_command_options[0].payload, "Say hello");
    assert_eq!(config.slash_command_options[1].label, "Help");
    assert_eq!(config.slash_command_options[1].payload, "What can you do?");
    assert_eq!(config.slash_command_options[2].label, "Status");
    assert_eq!(config.slash_command_options[2].payload, "Show status");
}

// ── require_mention ────────────────────────────────────────────────────────────

#[test]
fn require_mention_defaults_to_false() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert!(!config.require_mention);
}

#[test]
fn require_mention_set_true() {
    let env = base_env();
    env.set("SLACK_REQUIRE_MENTION", "true");
    let config = SlackAgentConfig::from_env(&env);
    assert!(config.require_mention);
}

#[test]
fn require_mention_set_one() {
    let env = base_env();
    env.set("SLACK_REQUIRE_MENTION", "1");
    let config = SlackAgentConfig::from_env(&env);
    assert!(config.require_mention);
}

#[test]
fn require_mention_set_false() {
    let env = base_env();
    env.set("SLACK_REQUIRE_MENTION", "false");
    let config = SlackAgentConfig::from_env(&env);
    assert!(!config.require_mention);
}

// ── stream_mode ───────────────────────────────────────────────────────────────

#[test]
fn stream_mode_defaults_to_partial() {
    let config = SlackAgentConfig::from_env(&base_env());
    assert_eq!(config.stream_mode, StreamMode::Partial);
}

#[test]
fn stream_mode_set_block() {
    let env = base_env();
    env.set("SLACK_STREAM_MODE", "block");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.stream_mode, StreamMode::Block);
}

#[test]
fn stream_mode_set_off() {
    let env = base_env();
    env.set("SLACK_STREAM_MODE", "off");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.stream_mode, StreamMode::Off);
}

#[test]
fn stream_mode_unknown_falls_back_to_partial() {
    let env = base_env();
    env.set("SLACK_STREAM_MODE", "unknown");
    let config = SlackAgentConfig::from_env(&env);
    assert_eq!(config.stream_mode, StreamMode::Partial);
}

// ── account_id ────────────────────────────────────────────────────────────

#[test]
fn account_id_default_is_none() {
    assert!(SlackAgentConfig::from_env(&base_env()).account_id.is_none());
}

#[test]
fn account_id_set() {
    let env = base_env();
    env.set("SLACK_ACCOUNT_ID", "workspace1");
    assert_eq!(
        SlackAgentConfig::from_env(&env).account_id.as_deref(),
        Some("workspace1")
    );
}

#[test]
fn account_id_empty_string_is_none() {
    let env = base_env();
    env.set("SLACK_ACCOUNT_ID", "");
    assert!(SlackAgentConfig::from_env(&env).account_id.is_none());
}
