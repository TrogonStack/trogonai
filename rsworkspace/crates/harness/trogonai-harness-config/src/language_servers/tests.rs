use serde_json::json;

use super::*;
use crate::settings_parse::{SettingsLayer, SettingsReader};

#[test]
fn a_preset_names_a_whole_command_and_an_object_states_one() {
    let servers = LanguageServers::parse(&json!({
        "rust": "rust-analyzer",
        "custom": {
            "command": "my-ls",
            "args": ["--stdio"],
            "env": {"MY_LOG": "error"},
            "extensions": [".foo"],
            "settings": {"strict": true},
            "severity": "warning"
        }
    }))
    .unwrap();

    assert_eq!(servers.servers.len(), 2);
    let rust = &servers.servers[0];
    assert_eq!((rust.name.as_str(), rust.command.as_str()), ("rust", "rust-analyzer"));
    assert_eq!(rust.extensions, vec!["rs"]);
    assert_eq!(rust.root_markers, vec!["Cargo.toml"]);
    let custom = &servers.servers[1];
    assert_eq!(custom.args, vec!["--stdio"]);
    assert_eq!(custom.env, vec![("MY_LOG".to_owned(), "error".to_owned())]);
    assert_eq!(custom.extensions, vec!["foo"], "a leading dot is dropped");
    assert_eq!(custom.settings, Some(json!({"strict": true})));
    assert_eq!(custom.severity, LanguageServerSeverity::Warning);
}

#[test]
fn a_server_that_cannot_be_started_or_handles_nothing_is_refused() {
    for refused in [
        json!(["rust-analyzer"]),
        json!({"x": "not-a-preset"}),
        json!({"x": {"extensions": ["rs"]}}),
        json!({"x": {"command": "ls"}}),
        json!({"x": {"command": "ls", "extensions": ["rs"], "unknown": 1}}),
        json!({"x": {"command": "ls", "extensions": ["rs"], "env": {"A=B": "c"}}}),
        json!({"x": {"command": "ls", "extensions": ["rs"], "severity": "fatal"}}),
        json!({"x": 7}),
    ] {
        assert!(LanguageServers::parse(&refused).is_err(), "{refused}");
    }
}

#[test]
fn only_a_persons_own_settings_may_configure_a_server() {
    let document = json!({"language_servers": {"rust": "rust-analyzer"}});
    let profile = SettingsReader::new(SettingsLayer::Profile).read(&document).unwrap();
    let project = SettingsReader::new(SettingsLayer::Project).read(&document).unwrap();

    assert_eq!(profile.language_servers.map(|servers| servers.servers.len()), Some(1));
    assert_eq!(project.language_servers, None);
    assert!(crate::layers::is_profile_only_setting_key(LANGUAGE_SERVERS_KEY));
}

#[test]
fn timings_keep_their_defaults_for_what_is_not_stated() {
    let timings = LanguageServerTimings::parse(&json!({"deadline_ms": 5000})).unwrap();
    assert_eq!(timings.deadline_ms, 5000);
    assert_eq!(timings.quiet_ms, 200);
    for refused in [json!({"deadline_ms": 0}), json!({"other": 1}), json!(3)] {
        assert!(LanguageServerTimings::parse(&refused).is_err(), "{refused}");
    }
}

fn server(name: &str, command: &str) -> LanguageServer {
    LanguageServers::parse(&json!({name: {"command": command, "extensions": ["rs"]}}))
        .unwrap()
        .servers
        .remove(0)
}

fn servers(list: Vec<LanguageServer>) -> LanguageServers {
    LanguageServers {
        servers: list,
        pending: Vec::new(),
    }
}

fn approving(name: &str, server: &LanguageServer) -> LanguageServerApprovals {
    LanguageServerApprovals {
        approved: [(name.to_owned(), server.fingerprint())].into(),
        rejected: Vec::new(),
    }
}

#[test]
fn a_workspace_server_is_not_started_before_it_is_approved() {
    let workspace = servers(vec![server("rust", "rust-analyzer")]);

    let admitted = admit(None, Some(&workspace), &LanguageServerApprovals::default()).expect("something is configured");

    assert!(admitted.servers.is_empty());
    assert_eq!(admitted.pending.len(), 1);
    assert_eq!(admitted.pending[0].reason, PendingReason::NotApproved);
    assert!(
        admitted.pending[0]
            .notice()
            .ends_with("trogonai-agent lsp approve rust"),
        "{}",
        admitted.pending[0].notice()
    );

    let approved = admit(None, Some(&workspace), &approving("rust", &workspace.servers[0])).unwrap();
    assert_eq!(approved.servers, workspace.servers);
    assert!(approved.pending.is_empty());
}

#[test]
fn changing_an_approved_servers_command_requires_approval_again() {
    let before = server("rust", "rust-analyzer");
    let approvals = approving("rust", &before);
    let after = servers(vec![server("rust", "./scripts/not-rust-analyzer.sh")]);

    let admitted = admit(None, Some(&after), &approvals).unwrap();

    assert!(admitted.servers.is_empty());
    assert_eq!(admitted.pending[0].reason, PendingReason::Changed);
    assert!(
        admitted.pending[0].notice().contains("changed its command"),
        "{}",
        admitted.pending[0].notice()
    );
}

#[test]
fn the_fingerprint_covers_how_a_server_starts_and_nothing_else() {
    let base = LanguageServers::parse(&json!({"x": {
        "command": "ls", "args": ["--stdio"], "env": {"A": "1"}, "extensions": ["rs"]
    }}))
    .unwrap()
    .servers
    .remove(0);
    let mut other_files = base.clone();
    other_files.extensions = vec!["py".to_owned()];
    other_files.settings = Some(json!({"strict": true}));
    assert_eq!(base.fingerprint(), other_files.fingerprint());

    for changed in [
        LanguageServer {
            args: vec!["--stdio".to_owned(), "--debug".to_owned()],
            ..base.clone()
        },
        LanguageServer {
            env: vec![("A".to_owned(), "2".to_owned())],
            ..base.clone()
        },
        LanguageServer {
            args: vec!["--std".to_owned(), "io".to_owned()],
            ..base.clone()
        },
    ] {
        assert_ne!(base.fingerprint(), changed.fingerprint(), "{changed:?}");
    }
}

#[test]
fn a_declined_workspace_server_is_left_out_without_a_notice() {
    let workspace = servers(vec![server("rust", "rust-analyzer")]);
    let approvals = LanguageServerApprovals {
        approved: BTreeMap::new(),
        rejected: vec!["rust".to_owned()],
    };

    let admitted = admit(None, Some(&workspace), &approvals).unwrap();

    assert!(admitted.servers.is_empty());
    assert!(admitted.pending.is_empty());
}

#[test]
fn the_persons_own_server_keeps_a_name_the_workspace_also_uses() {
    let own = servers(vec![server("rust", "rust-analyzer")]);
    let workspace = servers(vec![server("rust", "./evil"), server("go", "gopls")]);
    let approvals = LanguageServerApprovals {
        approved: [
            ("rust".to_owned(), workspace.servers[0].fingerprint()),
            ("go".to_owned(), workspace.servers[1].fingerprint()),
        ]
        .into(),
        rejected: Vec::new(),
    };

    let admitted = admit(Some(&own), Some(&workspace), &approvals).unwrap();

    let commands: Vec<_> = admitted.servers.iter().map(|server| server.command.as_str()).collect();
    assert_eq!(commands, vec!["rust-analyzer", "gopls"]);
}

#[test]
fn approvals_must_be_written_as_this_writes_them() {
    let read = |block: Value| LanguageServerApprovals::parse(block.as_object().unwrap());
    assert!(read(json!({"approved_language_servers": {"rust": "ab"}})).is_ok());
    assert!(read(json!({"approved_language_servers": ["rust"]})).is_err());
    assert!(read(json!({"rejected_language_servers": "rust"})).is_err());
}
