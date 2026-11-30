use super::*;
use crate::bot_token::{BlankBotTokenError, BotToken};
use trogon_std::env::InMemoryEnv;

/// A platform shaped like a real one, so every variable name below is the one
/// an operator of such a bridge would set.
const CHAT: Platform = Platform {
    channel: "telegram",
    name: "Telegram",
    env_prefix: "TELEGRAM",
    default_stream: "TELEGRAM",
    user_ids: UserIdFormat::Signed,
};

fn load(env: &InMemoryEnv) -> Result<BridgeSettings, SettingsError> {
    BridgeSettings::from_env(env, &CHAT)
}

/// Why the settings did not load. `BridgeSettings` is not `Debug` (it holds a
/// token), so `expect_err` is out and the failure has to be taken by pattern.
fn rejection(env: &InMemoryEnv) -> SettingsError {
    let Err(error) = load(env) else {
        panic!("this environment must not configure the bridge");
    };
    error
}

/// A token is the one required variable, so every way of not supplying one has
/// to fail the same way. Compose renders an unset variable as the empty string,
/// which is why blank is not merely tolerated-but-odd: it is the common case.
#[test]
fn a_blank_bot_token_fails_like_an_unset_one() {
    for token in ["", "   ", "\n"] {
        assert!(matches!(BotToken::new(token), Err(BlankBotTokenError)), "{token:?}");

        let env = InMemoryEnv::new();
        env.set("TELEGRAM_BOT_TOKEN", token);
        assert!(
            matches!(rejection(&env), SettingsError::BotToken { .. }),
            "blank token {token:?} must be refused as a token, not as something else"
        );
    }

    assert!(matches!(rejection(&InMemoryEnv::new()), SettingsError::BotToken { .. }));
}

/// The bridge resolves claims from exactly the bucket the gateway publishes
/// them to. The gateway provisions `DEFAULT_CLAIM_BUCKET` unconditionally and
/// stamps that name into every claim header, so this is not a default the
/// environment may override: a different value here resolves nothing. Setting
/// the variable that used to steer it must therefore change nothing.
#[test]
fn the_claim_bucket_is_the_gateways_bucket_and_the_environment_cannot_move_it() {
    let env = InMemoryEnv::new();
    env.set("TELEGRAM_BOT_TOKEN", "secret-token");
    env.set("TROGON_CLAIM_BUCKET", "somewhere-the-gateway-never-writes");

    let config = load(&env).expect("config");
    assert_eq!(config.claim_bucket, ClaimBucket::default());
}

/// A token read from a file or a heredoc arrives with a trailing newline, which
/// Telegram rejects without saying which byte was wrong.
#[test]
fn a_bot_token_is_trimmed() {
    let env = InMemoryEnv::new();
    env.set("TELEGRAM_BOT_TOKEN", "  secret-token\n");
    let config = load(&env).expect("config");
    assert_eq!(config.bot_token.as_str(), "secret-token");
}

/// Every optional variable has a default, and a deployment that renders an
/// unset variable as blank must land on that default rather than on an empty
/// bucket prefix or stream name.
#[test]
fn blank_optional_variables_fall_back_to_their_defaults() {
    let env = InMemoryEnv::new();
    env.set("TELEGRAM_BOT_TOKEN", "secret-token");
    for key in [
        "CHANNEL_PREFIX",
        "TELEGRAM_INBOUND_STREAM",
        "TELEGRAM_BOT_ACCOUNT",
        "CHANNEL_AGENT_ID",
        "CHANNEL_AGENT_CWD",
        "CHANNEL_SEED_TELEGRAM_USERS",
    ] {
        env.set(key, "");
    }

    let config = load(&env).expect("config");
    assert_eq!(config.channel_prefix, "prod");
    assert_eq!(config.inbound_stream, "TELEGRAM");
    assert_eq!(config.account.account(), "bot");
    assert_eq!(config.agent_id.as_str(), "default");
    assert_eq!(config.agent_cwd, std::env::temp_dir());
    assert!(config.seed_users.is_empty());
}

/// The trigger list is the exception to blank-means-absent: an empty list is how
/// a deployment says "recognize no commands and forward everything", so a blank
/// value must not be quietly replaced by the defaults.
#[test]
fn a_blank_trigger_list_means_no_triggers_rather_than_the_defaults() {
    let env = InMemoryEnv::new();
    env.set("TELEGRAM_BOT_TOKEN", "secret-token");
    env.set("CHANNEL_NEW_SESSION_TRIGGERS", "");
    let config = load(&env).expect("config");
    assert_eq!(config.command_triggers.parse("/new", "bot").command, None);

    let env = InMemoryEnv::new();
    env.set("TELEGRAM_BOT_TOKEN", "secret-token");
    let config = load(&env).expect("config");
    assert_eq!(
        config.command_triggers.parse("/new", "bot").command,
        Some(trogon_channel::Command::NewSession)
    );
}

/// A seeded user id becomes a Telegram chat id, so a typo has to stop the
/// bridge at boot rather than silently seed a shorter list: the operator who
/// wrote it would otherwise find out only when that person is refused, and the
/// message has to name the entry so they know which one.
#[test]
fn a_seed_list_with_an_unparseable_id_fails_and_names_it() {
    let env = InMemoryEnv::new();
    env.set("TELEGRAM_BOT_TOKEN", "secret-token");
    env.set("CHANNEL_SEED_TELEGRAM_USERS", "42, not-an-id ,43");

    let error = rejection(&env);
    let SettingsError::SeedUser { entry, .. } = &error else {
        panic!("an unparseable seed id must be refused as one: {error}");
    };
    assert_eq!(entry, "not-an-id");
    // The whole rendered line, because the entry alone does not tell an operator
    // which variable to open: both halves of that sentence are the message.
    assert_eq!(
        error.to_string(),
        r#"CHANNEL_SEED_TELEGRAM_USERS contains an entry that is not a Telegram user id: "not-an-id""#
    );
}

/// Every value a deployment can get wrong has to be refused as itself: an
/// operator reading a boot failure is being told which variable to go and edit.
#[test]
fn each_unusable_value_is_refused_as_the_variable_it_came_from() {
    let env = InMemoryEnv::new();
    env.set("TELEGRAM_BOT_TOKEN", "secret-token");
    env.set("CHANNEL_NEW_SESSION_TRIGGERS", "/new session");
    assert!(matches!(
        rejection(&env),
        SettingsError::CommandTriggers(CommandTriggerError::MultipleTokens)
    ));

    let env = InMemoryEnv::new();
    env.set("TELEGRAM_BOT_TOKEN", "secret-token");
    env.set(acp_nats::ENV_ACP_PREFIX, "not a prefix");
    assert!(matches!(
        rejection(&env),
        SettingsError::AcpPrefix(AcpPrefixError::InvalidCharacter(' '))
    ));
}

/// The account and the agent id become endpoint tokens, and both are values a
/// person plausibly mistypes: Telegram displays the account as `@mybot`, and a
/// dotted name reads like a hostname. Neither may be discovered later. An
/// account that is not a token can name no endpoint, so the bridge would read
/// every update, find no principal, ack it, and answer nobody; an agent id that
/// is not a token would fail on the first message of every conversation.
#[test]
fn an_account_or_agent_id_that_cannot_be_a_token_stops_the_boot() {
    let env = InMemoryEnv::new();
    env.set("TELEGRAM_BOT_TOKEN", "secret-token");
    env.set("TELEGRAM_BOT_ACCOUNT", "@mybot");
    let error = rejection(&env);
    assert!(
        matches!(
            error,
            SettingsError::BotAccount {
                source: EndpointError::InvalidCharacter('@'),
                ..
            }
        ),
        "the account must be refused as the account: {error}"
    );
    assert_eq!(
        error.to_string(),
        "TELEGRAM_BOT_ACCOUNT is not usable as the account half of an endpoint"
    );

    let env = InMemoryEnv::new();
    env.set("TELEGRAM_BOT_TOKEN", "secret-token");
    env.set("CHANNEL_AGENT_ID", "my.agent");
    let error = rejection(&env);
    assert!(
        matches!(error, SettingsError::AgentId(EndpointError::InvalidCharacter('.'))),
        "the agent id must be refused as the agent id: {error}"
    );
    assert_eq!(error.to_string(), "CHANNEL_AGENT_ID is not a usable agent id");
}

#[test]
fn set_variables_are_read_and_trimmed() {
    let env = InMemoryEnv::new();
    env.set("TELEGRAM_BOT_TOKEN", "secret-token");
    env.set("CHANNEL_PREFIX", " staging ");
    env.set("TELEGRAM_INBOUND_STREAM", "TG");
    env.set("TELEGRAM_BOT_ACCOUNT", "mybot");
    env.set("CHANNEL_AGENT_ID", "coder");
    env.set("CHANNEL_AGENT_CWD", "/workspace");
    env.set("CHANNEL_SEED_TELEGRAM_USERS", "42, 43 ,,");

    let config = load(&env).expect("config");
    assert_eq!(config.channel_prefix, "staging");
    assert_eq!(config.inbound_stream, "TG");
    assert_eq!(config.account.account(), "mybot");
    assert_eq!(config.agent_id.as_str(), "coder");
    assert_eq!(config.agent_cwd, PathBuf::from("/workspace"));
    assert_eq!(
        config.seed_users,
        vec![SafeToken::from(42_i64), SafeToken::from(43_i64)]
    );
}

/// Platforms write user ids differently, and a seed entry must be one in the
/// platform's own format: an unsigned platform refuses a negative id.
#[test]
fn seed_users_are_parsed_in_the_platforms_own_id_format() {
    let unsigned = Platform {
        user_ids: UserIdFormat::Unsigned,
        ..CHAT
    };
    let env = InMemoryEnv::new();
    env.set("TELEGRAM_BOT_TOKEN", "secret-token");
    env.set("CHANNEL_SEED_TELEGRAM_USERS", "-42");
    assert!(load(&env).is_ok(), "a signed platform takes a negative id");
    let Err(error) = BridgeSettings::from_env(&env, &unsigned) else {
        panic!("an unsigned platform must refuse a negative id");
    };
    assert!(matches!(error, SettingsError::SeedUser { .. }), "{error}");
}

/// A platform whose ids are tokens takes any id that can be part of an
/// endpoint, and refuses one that cannot.
#[test]
fn token_user_ids_are_taken_as_they_are_and_refused_if_they_cannot_be_endpoints() {
    let tokens = Platform {
        user_ids: UserIdFormat::Token,
        ..CHAT
    };
    let env = InMemoryEnv::new();
    env.set("TELEGRAM_BOT_TOKEN", "secret-token");
    env.set("CHANNEL_SEED_TELEGRAM_USERS", "U0123ABCD");
    let Ok(settings) = BridgeSettings::from_env(&env, &tokens) else {
        panic!("a token id seeds");
    };
    assert_eq!(settings.seed_users, vec![SafeToken::new("U0123ABCD").expect("token")]);

    env.set("CHANNEL_SEED_TELEGRAM_USERS", "U01.23");
    let Err(error) = BridgeSettings::from_env(&env, &tokens) else {
        panic!("an id that cannot be an endpoint is refused");
    };
    assert!(matches!(error, SettingsError::SeedUser { .. }), "{error}");
}

/// The turn limit has a default, and a value that is not a positive count is
/// refused as the variable it came from.
#[test]
fn the_turn_limit_defaults_and_refuses_what_is_not_a_count() {
    let env = InMemoryEnv::new();
    env.set("TELEGRAM_BOT_TOKEN", "secret-token");
    assert_eq!(load(&env).expect("settings").turn_limit.get(), 16);

    env.set("CHANNEL_MAX_CONCURRENT_TURNS", "4");
    assert_eq!(load(&env).expect("settings").turn_limit.get(), 4);

    env.set("CHANNEL_MAX_CONCURRENT_TURNS", "0");
    assert!(matches!(rejection(&env), SettingsError::TurnLimit(_)));
}

/// The media tool is opt-in: unset, sessions get no tools; set, it must be a
/// path the agent can launch without knowing the bridge's working directory.
#[test]
fn the_media_tool_is_offered_only_when_configured_and_only_by_absolute_path() {
    let env = InMemoryEnv::new();
    env.set("TELEGRAM_BOT_TOKEN", "secret-token");
    assert!(load(&env).expect("config").media_tool.is_none());

    env.set("CHANNEL_MEDIA_MCP_COMMAND", " /opt/trogon/channel-media-mcp ");
    assert!(
        matches!(rejection(&env), SettingsError::MediaTool(MediaToolError::MissingConfig)),
        "a tool with no settings could not reach NATS, and would fail every session"
    );

    env.set("CHANNEL_MEDIA_MCP_CONFIG", " /etc/trogon/channel-media.toml ");
    assert_eq!(
        load(&env).expect("config").media_tool,
        Some(MediaTool::new("/opt/trogon/channel-media-mcp", "/etc/trogon/channel-media.toml").expect("absolute"))
    );

    env.set("CHANNEL_MEDIA_MCP_COMMAND", "channel-media-mcp");
    assert!(matches!(
        rejection(&env),
        SettingsError::MediaTool(MediaToolError::Command(_))
    ));
    env.set("CHANNEL_MEDIA_MCP_COMMAND", "/opt/trogon/channel-media-mcp");
    env.set("CHANNEL_MEDIA_MCP_CONFIG", "channel-media.toml");
    assert!(matches!(
        rejection(&env),
        SettingsError::MediaTool(MediaToolError::Config(_))
    ));
}
