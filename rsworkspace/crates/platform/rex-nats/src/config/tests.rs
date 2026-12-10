use std::path::PathBuf;

use trogon_identity_types::SubjectPrincipal;
use trogon_service_config::{NatsArgs, RuntimeConfigArgs};
use trogon_std::env::InMemoryEnv;

use super::*;
use crate::subjects::{AdapterMethod, BlockKey, SessionKey, SubjectTarget};

fn config_file(contents: &str) -> tempfile::NamedTempFile {
    let file = tempfile::Builder::new()
        .suffix(".toml")
        .tempfile()
        .expect("temp config");
    std::fs::write(file.path(), contents).expect("write config");
    file
}

#[test]
fn loads_required_host_socket_and_nats_settings() {
    let file = config_file(
        r#"
host_alias = "host-a"
rex_socket = "/tmp/rex.sock"

[nats]
url = "nats://nats.example:4222"
"#,
    );
    let settings = Settings::from_file(file.path(), &InMemoryEnv::new()).expect("settings");
    assert_eq!(settings.host_alias.as_str(), "host-a");
    assert_eq!(settings.rex_socket, PathBuf::from("/tmp/rex.sock"));
    assert_eq!(settings.nats.servers, vec!["nats://nats.example:4222".to_owned()]);
}

#[test]
fn host_alias_is_required() {
    let file = config_file(
        r#"
rex_socket = "/tmp/rex.sock"
"#,
    );
    assert!(matches!(
        Settings::from_file(file.path(), &InMemoryEnv::new()),
        Err(ConfigError::MissingHostAlias)
    ));
}

#[test]
fn rex_socket_is_required() {
    let file = config_file(
        r#"
host_alias = "host-a"
"#,
    );
    assert!(matches!(
        Settings::from_file(file.path(), &InMemoryEnv::new()),
        Err(ConfigError::MissingRexSocket)
    ));
}

#[test]
fn host_alias_must_be_token_safe() {
    let file = config_file(
        r#"
host_alias = "bad.host"
rex_socket = "/tmp/rex.sock"
"#,
    );
    assert!(matches!(
        Settings::from_file(file.path(), &InMemoryEnv::new()),
        Err(ConfigError::HostAlias(_))
    ));
}

#[test]
fn environment_supplies_required_values() {
    let env = InMemoryEnv::new();
    env.set("REX_HOST_ALIAS", "host-b");
    env.set("REX_SOCKET", "/tmp/other-rex.sock");
    let file = config_file("");
    let settings = Settings::from_file(file.path(), &env).expect("settings from env");
    assert_eq!(settings.host_alias.as_str(), "host-b");
    assert_eq!(settings.rex_socket, PathBuf::from("/tmp/other-rex.sock"));
}

#[test]
fn loads_target_scoped_grants() {
    let file = config_file(
        r#"
host_alias = "host-a"
rex_socket = "/tmp/rex.sock"

[[grants]]
principal = "agent.build-agent"
method = "SendInput"
target = "block.018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3"

[[grants]]
principal = "agent.build-agent"
method = "ReadScreen"
target = "session.8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01"
"#,
    );
    let settings = Settings::from_file(file.path(), &InMemoryEnv::new()).expect("settings");
    assert_eq!(
        settings.grants,
        GrantSet::new(vec![
            Grant::new(
                SubjectPrincipal::from_tokens("agent", "build-agent").expect("principal"),
                AdapterMethod::SendInput,
                SubjectTarget::Block(BlockKey::new("018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3").expect("block")),
            ),
            Grant::new(
                SubjectPrincipal::from_tokens("agent", "build-agent").expect("principal"),
                AdapterMethod::ReadScreen,
                SubjectTarget::Session(SessionKey::new("8f4c6d4e-2d0f-4b0d-9a1b-6e4df3ef6d01").expect("session")),
            ),
        ])
    );
}

#[test]
fn invalid_grant_is_rejected_with_its_position() {
    let file = config_file(
        r#"
host_alias = "host-a"
rex_socket = "/tmp/rex.sock"

[[grants]]
principal = "agent.build-agent"
method = "SendInput"
target = "block.bad.key"
"#,
    );
    assert!(matches!(
        Settings::from_file(file.path(), &InMemoryEnv::new()),
        Err(ConfigError::Grant { index: 1, .. })
    ));
}

#[test]
fn cli_nats_url_overrides_file_and_environment() {
    let file = config_file(
        r#"
host_alias = "host-a"
rex_socket = "/tmp/rex.sock"

[nats]
url = "file:4222"
"#,
    );
    let env = InMemoryEnv::new();
    env.set("NATS_URL", "env:4222");
    let args = RuntimeConfigArgs {
        config: Some(file.path().to_path_buf()),
        nats: NatsArgs {
            nats_url: Some("cli:4222".to_owned()),
            ..Default::default()
        },
    };
    let settings = Settings::load(&args, &env).expect("settings");
    assert_eq!(settings.nats.servers, vec!["cli:4222".to_owned()]);
}

#[test]
fn unknown_fields_are_rejected() {
    let file = config_file(
        r#"
host_alias = "host-a"
rex_socket = "/tmp/rex.sock"
unknown_setting = true
"#,
    );
    assert!(matches!(
        Settings::from_file(file.path(), &InMemoryEnv::new()),
        Err(ConfigError::Load(_))
    ));
}
