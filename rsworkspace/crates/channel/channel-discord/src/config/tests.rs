use super::DiscordConfig;
use trogon_std::env::InMemoryEnv;

fn load(env: &InMemoryEnv) -> DiscordConfig {
    env.set("DISCORD_BOT_TOKEN", "secret-token");
    let Ok(config) = DiscordConfig::from_env(env) else {
        panic!("this environment configures the bridge");
    };
    config
}

/// The shared settings read the Discord-prefixed variables, and the subject a
/// blank variable leaves behind is the gateway's default, not an empty filter
/// that would let every gateway event through.
#[test]
fn discord_variables_are_read_and_a_blank_subject_falls_back_to_the_default() {
    let env = InMemoryEnv::new();
    env.set("DISCORD_INBOUND_STREAM", "DC");
    env.set("DISCORD_INBOUND_SUBJECT", "");
    let config = load(&env);
    assert_eq!(config.settings.inbound_stream, "DC");
    assert_eq!(config.settings.bot_token.as_str(), "secret-token");
    assert_eq!(config.inbound_subject, "discord.message_create");

    let env = InMemoryEnv::new();
    env.set("DISCORD_INBOUND_SUBJECT", "dc.message_create");
    assert_eq!(load(&env).inbound_subject, "dc.message_create");
}
