use super::BridgeConfig;
use trogon_std::env::InMemoryEnv;

fn load(env: &InMemoryEnv) -> BridgeConfig {
    env.set("SLACK_BOT_TOKEN", "xoxb-secret");
    let Ok(config) = BridgeConfig::from_env(env) else {
        panic!("this environment configures the bridge");
    };
    config
}

/// The defaults are the gateway's own names for its sample `primary`
/// integration, so a bridge pointed at it needs no stream or subject settings.
#[test]
fn the_defaults_meet_the_gateways_primary_integration() {
    let config = load(&InMemoryEnv::new());
    assert_eq!(config.settings.inbound_stream, "SLACK_PRIMARY");
    assert_eq!(
        config.inbound_filters,
        ["slack-primary.event.>", "slack-primary.command.>"]
    );
    assert_eq!(config.acknowledge, "slack-primary.respond.command.>");
    assert_eq!(config.settings.bot_token.as_str(), "xoxb-secret");
    assert_eq!(config.api_base, "https://slack.com/api");
}

#[test]
fn slack_variables_are_read_and_seed_users_are_slack_ids() {
    let env = InMemoryEnv::new();
    env.set("SLACK_INBOUND_STREAM", "SLACK_ACME");
    env.set("SLACK_INBOUND_SUBJECT_PREFIX", "slack-acme");
    env.set("CHANNEL_SEED_SLACK_USERS", "U0123ABCD, U0456EFGH");
    env.set("SLACK_API_BASE_URL", "https://slack-gov.com/api");
    let config = load(&env);
    assert_eq!(config.settings.inbound_stream, "SLACK_ACME");
    assert_eq!(config.inbound_filters, ["slack-acme.event.>", "slack-acme.command.>"]);
    assert_eq!(config.settings.seed_users.len(), 2);
    assert_eq!(config.api_base, "https://slack-gov.com/api");
}
