use super::{Settings, SettingsError};
use std::time::Duration;
use tempfile::TempDir;
use trogon_nats::{CredentialValue, Location, NatsAuth, NatsConfig};
use trogon_std::env::InMemoryEnv;

/// The environment a bridge asks for, as an agent that passes on nothing of its
/// own hands it over, with `config` as the settings file.
fn env(dir: &TempDir, account: &str, config: &str) -> InMemoryEnv {
    let path = dir.path().join("channel-media.toml");
    std::fs::write(&path, config).expect("write the settings file");
    let env = InMemoryEnv::new();
    env.set("CHANNEL_PREFIX", "prod");
    env.set("CHANNEL_MEDIA_ACCOUNT", account);
    env.set("CHANNEL_MEDIA_MCP_CONFIG", path.to_str().expect("a utf-8 path"));
    env
}

fn dir() -> TempDir {
    tempfile::tempdir().expect("a directory")
}

#[test]
fn the_account_is_a_channel_and_an_account_and_the_limits_default() {
    let settings = Settings::load(&env(&dir(), "telegram.mybot", "")).expect("settings");
    assert_eq!(settings.prefix, "prod");
    assert_eq!(
        (settings.account.channel(), settings.account.account()),
        ("telegram", "mybot")
    );
    assert_eq!(settings.wait, Duration::from_secs(30));
    assert_eq!(settings.max_inline_bytes, 5 * 1024 * 1024);
}

/// NATS comes from the settings file, with nothing but the three session
/// variables set: an agent that launches tool servers without its own
/// environment still gets one that can connect.
#[test]
fn nats_is_read_from_the_settings_file() {
    let config = r#"
        [nats]
        url = "nats://media:4222"
        creds = "/etc/trogon/media.creds"
    "#;
    let settings = Settings::load(&env(&dir(), "telegram.mybot", config)).expect("settings");
    assert_eq!(settings.nats.servers, ["nats://media:4222"]);
    assert!(
        matches!(&settings.nats.auth, NatsAuth::Credentials(Location::Path(path)) if path.ends_with("media.creds")),
        "{:?}",
        settings.nats.auth
    );
}

/// An agent's own NATS account, when it is passed on, is not taken for the
/// tool's: neither where the file says nothing nor where it would outrank it.
#[test]
fn nats_settings_in_the_agents_environment_are_not_the_tools() {
    let config = r#"
        [nats]
        token = "the-tools"
    "#;
    let dir = dir();
    let env = env(&dir, "telegram.mybot", config);
    env.set("NATS_URL", "nats://agent:4222");
    env.set("NATS_CREDS", "/etc/agent.creds");
    let NatsConfig { servers, auth, .. } = Settings::load(&env).expect("settings").nats;
    assert_eq!(servers, ["localhost:4222"]);
    assert!(
        matches!(&auth, NatsAuth::Token(CredentialValue::Literal(token)) if token.as_str() == "the-tools"),
        "{auth:?}"
    );
}

/// No settings file, or one that is not there, is refused rather than read as
/// NATS on this host without credentials.
#[test]
fn a_session_without_a_readable_settings_file_is_refused() {
    let dir = dir();
    let env = env(&dir, "telegram.mybot", "");
    let missing = dir.path().join("missing.toml");
    env.set("CHANNEL_MEDIA_MCP_CONFIG", missing.to_str().expect("a utf-8 path"));
    assert!(matches!(Settings::load(&env), Err(SettingsError::File(_))));
    env.set("CHANNEL_MEDIA_MCP_CONFIG", " ");
    assert!(matches!(Settings::load(&env), Err(SettingsError::MissingConfig)));
}

#[test]
fn a_session_without_an_account_or_with_a_malformed_one_is_refused() {
    let dir = dir();
    for (account, missing) in [("", true), ("telegram", false), ("telegram.my bot", false)] {
        let refused = Settings::load(&env(&dir, account, "")).expect_err("refused");
        assert!(
            match refused {
                SettingsError::MissingAccount => missing,
                SettingsError::Account(_) => !missing,
                _ => false,
            },
            "{account}: {refused:?}"
        );
    }
}

#[test]
fn the_limits_are_positive_numbers() {
    let dir = dir();
    let config = "wait_secs = 5\nmax_inline_bytes = 1024\n";
    let settings = Settings::load(&env(&dir, "telegram.mybot", config)).expect("settings");
    assert_eq!(
        (settings.wait, settings.max_inline_bytes),
        (Duration::from_secs(5), 1024)
    );
    for config in ["wait_secs = 0", "max_inline_bytes = \"lots\""] {
        let refused = Settings::load(&env(&dir, "telegram.mybot", config)).expect_err("refused");
        assert!(matches!(refused, SettingsError::File(_)), "{config}: {refused:?}");
    }
}
