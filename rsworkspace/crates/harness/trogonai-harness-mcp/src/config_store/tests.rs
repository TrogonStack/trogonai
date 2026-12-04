use std::path::PathBuf;

use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;
use crate::contract::McpTransport;

fn config_path() -> PathBuf {
    PathBuf::from("/home/person/.trogonai-agent/mcp.json")
}

fn command(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

fn read_back(files: &MemoryFileSystem) -> String {
    block_on(files.read_to_string(&config_path())).expect("the profile was written")
}

fn slack_intent() -> AddIntent {
    AddIntent::Slack {
        client_id: "registered-app-id".to_owned(),
        client_secret_env: "SLACK_APP_SECRET".to_owned(),
        callback_port: Some(43127),
    }
}

#[test]
fn the_slack_preset_adds_the_hosted_http_server_with_user_oauth_configuration() {
    let files = MemoryFileSystem::new();

    block_on(add_profile_server_at_path(&files, &config_path(), slack_intent())).expect("preset is added");

    let configs = block_on(load_config_from_path(&files, &config_path())).expect("profile");
    assert_eq!(configs.len(), 1);
    let slack = &configs[0];
    assert_eq!(slack.name, "slack");
    assert_eq!(slack.transport, McpTransport::Http);
    assert_eq!(slack.url.as_deref(), Some("https://mcp.slack.com/mcp"));
    let auth = slack.auth.as_ref().expect("OAuth configured");
    assert_eq!(auth.resource.as_deref(), Some("https://mcp.slack.com/mcp"));
    assert_eq!(auth.client_id.as_deref(), Some("registered-app-id"));
    assert_eq!(auth.client_secret_env.as_deref(), Some("SLACK_APP_SECRET"));
    assert_eq!(auth.callback_port, Some(43127));
    assert!(auth.scopes.is_empty(), "Slack advertises tool scopes at consent time");
}

#[test]
fn adding_the_same_slack_preset_is_idempotent_and_preserves_the_document() {
    let files = MemoryFileSystem::new();
    block_on(add_profile_server_at_path(&files, &config_path(), slack_intent())).expect("first add");
    let before = read_back(&files);

    block_on(add_profile_server_at_path(&files, &config_path(), slack_intent()))
        .expect("same configuration is idempotent");

    assert_eq!(read_back(&files), before);
}

#[test]
fn adding_the_slack_preset_never_overwrites_a_custom_server_named_slack() {
    let files = MemoryFileSystem::new();
    block_on(add_or_replace_local_server(
        &files,
        &config_path(),
        "slack",
        &command(&["custom-slack-bridge", "--stdio"]),
    ))
    .expect("custom Slack server");
    let before = read_back(&files);

    assert!(matches!(
        block_on(add_profile_server_at_path(&files, &config_path(), slack_intent())),
        Err(StoreError::ExistingServerConflict)
    ));
    assert_eq!(read_back(&files), before);
}

#[test]
fn direct_slack_intents_must_meet_the_profile_oauth_contract() {
    let files = MemoryFileSystem::new();
    let intent = AddIntent::Slack {
        client_id: "registered-app-id".to_owned(),
        client_secret_env: "NOT A VARIABLE".to_owned(),
        callback_port: Some(43127),
    };

    assert!(matches!(
        block_on(add_profile_server_at_path(&files, &config_path(), intent)),
        Err(StoreError::Config(ConfigError::InvalidOAuth))
    ));
    assert!(block_on(files.read_to_string(&config_path())).is_err());
}

#[test]
fn the_slack_preset_can_be_removed_through_the_existing_profile_action() {
    let files = MemoryFileSystem::new();
    block_on(add_profile_server_at_path(&files, &config_path(), slack_intent())).expect("preset is added");

    let removed =
        block_on(remove_profile_server_from_path(&files, &config_path(), "slack")).expect("preset is removed");

    assert!(removed.removed);
    assert!(
        block_on(load_config_from_path(&files, &config_path()))
            .expect("profile")
            .is_empty()
    );
}

#[test]
fn a_profile_that_has_never_configured_a_server_reads_as_none() {
    let files = MemoryFileSystem::new();

    let configs = block_on(load_config_from_path(&files, &config_path())).expect("a missing file configures nothing");

    assert!(configs.is_empty());
}

#[test]
fn the_first_server_on_a_new_machine_creates_the_profile_directory() {
    let files = MemoryFileSystem::new();

    block_on(add_or_replace_local_server(
        &files,
        &config_path(),
        "tools",
        &command(&["node", "server.js"]),
    ))
    .expect("the server is configured");

    assert_eq!(
        read_back(&files),
        concat!(
            r#"{"mcp":{"tools":{"type":"local","command":["node","server.js"],"#,
            r#""enabled":true,"startup_timeout_ms":30000,"operation_timeout_ms":60000,"#,
            r#""restart_limit":1}}}"#,
        ),
    );
}

#[test]
fn configuring_a_name_twice_replaces_the_server_instead_of_naming_it_twice() {
    let files = MemoryFileSystem::new();

    block_on(add_or_replace_local_server(
        &files,
        &config_path(),
        "tools",
        &command(&["node", "old.js"]),
    ))
    .expect("the first server is configured");
    block_on(add_or_replace_local_server(
        &files,
        &config_path(),
        "tools",
        &command(&["node", "new.js"]),
    ))
    .expect("the second server replaces it");

    let configs = block_on(load_config_from_path(&files, &config_path())).expect("the profile is read");
    assert_eq!(configs.len(), 1);
    assert_eq!(configs[0].args, vec![String::from("new.js")]);
}

#[test]
fn a_replaced_server_keeps_the_place_it_already_had() {
    let files = MemoryFileSystem::new();
    for name in ["alpha", "beta", "gamma"] {
        block_on(add_or_replace_local_server(
            &files,
            &config_path(),
            name,
            &command(&["node"]),
        ))
        .expect("the server is configured");
    }

    block_on(add_or_replace_local_server(
        &files,
        &config_path(),
        "beta",
        &command(&["deno"]),
    ))
    .expect("the server is replaced");

    let configs = block_on(load_config_from_path(&files, &config_path())).expect("the profile is read");
    let names: Vec<&str> = configs.iter().map(|config| config.name.as_str()).collect();
    assert_eq!(names, vec!["alpha", "beta", "gamma"]);
}

#[test]
fn an_edit_that_cannot_be_made_leaves_the_profile_exactly_as_it_was() {
    let files = MemoryFileSystem::new();
    block_on(add_or_replace_local_server(
        &files,
        &config_path(),
        "tools",
        &command(&["node"]),
    ))
    .expect("the server is configured");
    let before = read_back(&files);

    assert!(matches!(
        block_on(add_or_replace_local_server(
            &files,
            &config_path(),
            "../etc/passwd",
            &command(&["node"]),
        )),
        Err(StoreError::Config(ConfigError::InvalidServerName)),
    ));
    assert!(matches!(
        block_on(add_or_replace_local_server(&files, &config_path(), "empty", &[])),
        Err(StoreError::Config(ConfigError::MissingCommand)),
    ));

    assert_eq!(read_back(&files), before);
}

#[test]
fn removing_a_server_nobody_configured_changes_nothing() {
    let files = MemoryFileSystem::new().with_file(config_path(), r#"{"mcp":{"tools":{"command":"node"}}}"#);

    assert!(!block_on(remove_server_from_path(&files, &config_path(), "absent")).expect("the profile is read"));
    assert_eq!(read_back(&files), r#"{"mcp":{"tools":{"command":"node"}}}"#,);
}

#[test]
fn removing_a_server_leaves_the_others_where_they_were() {
    let files = MemoryFileSystem::new().with_file(
        config_path(),
        r#"{"mcp":{"a":{"command":"a"},"b":{"command":"b"},"c":{"command":"c"}}}"#,
    );

    assert!(block_on(remove_server_from_path(&files, &config_path(), "b")).expect("the profile is read"));

    let configs = block_on(load_config_from_path(&files, &config_path())).expect("the profile is read");
    let names: Vec<&str> = configs.iter().map(|config| config.name.as_str()).collect();
    assert_eq!(names, vec!["a", "c"]);
}

#[test]
fn a_document_nobody_could_have_meant_stops_the_edit_rather_than_being_overwritten() {
    let files = MemoryFileSystem::new().with_file(config_path(), "not json at all");

    assert!(matches!(
        block_on(add_or_replace_local_server(
            &files,
            &config_path(),
            "tools",
            &command(&["node"]),
        )),
        Err(StoreError::Config(ConfigError::InvalidJson)),
    ));
    assert_eq!(read_back(&files), "not json at all");
}

#[test]
fn profile_mutation_preserves_a_canonical_file_with_suspicious_sibling_maps() {
    let files = MemoryFileSystem::new().with_file(
        config_path(),
        concat!(
            r#"{"mcp":{"canonical":{"command":"one"}},"#,
            r#""MCP-Servers":{"shadow":{"command":"two"}},"metadata":{"owner":"team"}}"#,
        ),
    );
    let before = read_back(&files);

    assert!(matches!(
        block_on(add_or_replace_local_server(
            &files,
            &config_path(),
            "new",
            &command(&["node"]),
        )),
        Err(StoreError::AmbiguousServerKey),
    ));
    assert_eq!(read_back(&files), before);
}

#[test]
fn a_remote_server_survives_an_edit_to_a_local_one() {
    let files = MemoryFileSystem::new().with_file(
        config_path(),
        r#"{"mcp":{"docs":{"type":"http","url":"https://mcp.example/api"}}}"#,
    );

    block_on(add_or_replace_local_server(
        &files,
        &config_path(),
        "tools",
        &command(&["node"]),
    ))
    .expect("the server is configured");

    let configs = block_on(load_config_from_path(&files, &config_path())).expect("the profile is read");
    assert_eq!(configs.len(), 2);
    assert_eq!(configs[0].transport, McpTransport::Http);
    assert_eq!(configs[0].url.as_deref(), Some("https://mcp.example/api"));
    assert_eq!(configs[1].transport, McpTransport::Stdio);
}
