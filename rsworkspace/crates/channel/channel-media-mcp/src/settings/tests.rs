use super::{Settings, SettingsError};
use std::time::Duration;
use trogon_std::env::InMemoryEnv;

fn env(account: &str) -> InMemoryEnv {
    let env = InMemoryEnv::new();
    env.set("CHANNEL_PREFIX", "prod");
    env.set("CHANNEL_MEDIA_ACCOUNT", account);
    env
}

#[test]
fn the_account_is_a_channel_and_an_account_and_the_limits_default() {
    let settings = Settings::from_env(&env("telegram.mybot")).expect("settings");
    assert_eq!(settings.prefix, "prod");
    assert_eq!(
        (settings.account.channel(), settings.account.account()),
        ("telegram", "mybot")
    );
    assert_eq!(settings.wait, Duration::from_secs(30));
    assert_eq!(settings.max_inline_bytes, 5 * 1024 * 1024);
}

#[test]
fn a_session_without_an_account_or_with_a_malformed_one_is_refused() {
    let none = InMemoryEnv::new();
    none.set("CHANNEL_PREFIX", "prod");
    assert!(matches!(Settings::from_env(&none), Err(SettingsError::MissingAccount)));
    assert!(matches!(
        Settings::from_env(&env("telegram")),
        Err(SettingsError::Account(_))
    ));
    assert!(matches!(
        Settings::from_env(&env("telegram.my bot")),
        Err(SettingsError::Account(_))
    ));
}

#[test]
fn the_limits_are_positive_numbers() {
    let env = env("telegram.mybot");
    env.set("CHANNEL_MEDIA_WAIT_SECS", "5");
    env.set("CHANNEL_MEDIA_MAX_INLINE_BYTES", "1024");
    let settings = Settings::from_env(&env).expect("settings");
    assert_eq!(
        (settings.wait, settings.max_inline_bytes),
        (Duration::from_secs(5), 1024)
    );

    env.set("CHANNEL_MEDIA_WAIT_SECS", "0");
    assert!(matches!(Settings::from_env(&env), Err(SettingsError::Wait)));
    env.set("CHANNEL_MEDIA_WAIT_SECS", "5");
    env.set("CHANNEL_MEDIA_MAX_INLINE_BYTES", "lots");
    assert!(matches!(Settings::from_env(&env), Err(SettingsError::MaxInlineBytes)));
}
