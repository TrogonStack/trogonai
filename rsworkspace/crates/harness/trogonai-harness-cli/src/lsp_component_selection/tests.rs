//! Unit tests for the `lsp_component_selection` module.

use trogonai_harness_config::{SettingsLayer, SettingsReader};

use super::*;

fn settings(document: &str) -> trogonai_harness_config::Settings {
    SettingsReader::new(SettingsLayer::Profile)
        .read_json(document)
        .expect("valid settings")
}

#[test]
fn configured_servers_become_the_clients_configuration_with_their_timings() {
    let settings = settings(
        r#"{"language_servers": {"rust": "rust-analyzer", "py": {"command": "pylsp", "extensions": ["py"], "severity": "warning"}},
                "language_server_diagnostics": {"quiet_ms": 50}}"#,
    );
    let config = config_for(
        settings.language_servers.as_ref(),
        settings.language_server_timings.unwrap_or_default(),
        &[PathBuf::from("/work")],
    )
    .expect("servers configured");

    assert_eq!(config.roots, vec![PathBuf::from("/work")]);
    assert_eq!(config.servers.len(), 2);
    assert_eq!(config.servers[0].program, "rust-analyzer");
    assert_eq!(config.servers[1].min_severity, trogonai_harness_host::Severity::Warning);
    assert_eq!(config.quiet, Duration::from_millis(50));
}

#[test]
fn no_configured_server_means_no_configuration() {
    let none = |document: &str| {
        let settings = settings(document);
        config_for(
            settings.language_servers.as_ref(),
            LanguageServerTimings::default(),
            &[],
        )
    };
    assert!(none("{}").is_none());
    assert!(none(r#"{"language_servers": {}}"#).is_none());
}

#[test]
fn the_listing_names_each_servers_source_and_what_is_decided() {
    let mut settings = settings(r#"{"language_servers": {"rust": "rust-analyzer"}}"#);
    let workspace = SettingsReader::new(SettingsLayer::Project)
        .read_json(
            r#"{"language_servers": {
                    "rust": {"command": "./evil", "extensions": ["rs"]},
                    "go": "gopls",
                    "py": "pyright",
                    "ts": "typescript-language-server"}}"#,
        )
        .unwrap()
        .workspace_language_servers
        .unwrap();
    let fingerprint = |name: &str| {
        workspace
            .servers
            .iter()
            .find(|server| server.name == name)
            .unwrap()
            .fingerprint()
    };
    settings.language_server_approvals = Some(trogonai_harness_config::LanguageServerApprovals {
        approved: [
            ("go".to_owned(), fingerprint("go")),
            ("ts".to_owned(), "an-older-command".to_owned()),
        ]
        .into(),
        rejected: vec!["py".to_owned()],
    });
    settings.workspace_language_servers = Some(workspace);

    let listed = render_trust(&settings);

    assert_eq!(
        listed,
        "rust  rust-analyzer  (your settings)\n\
             rust  ./evil  (workspace; yours runs instead)\n\
             go  gopls  (workspace; approved)\n\
             py  pyright-langserver --stdio  (workspace; declined)\n\
             ts  typescript-language-server --stdio  (workspace; changed since approved, waiting for approval)\n"
    );
}

#[test]
fn only_a_half_configured_setup_has_something_to_say() {
    assert!(Missing::NoComponent.notice().is_some());
    assert!(Missing::NoServers.notice().is_some());
    assert_eq!(Missing::NotRequested.notice(), None);
}
