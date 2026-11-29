use super::*;

fn config(path: &str, settings: Option<&str>, max_frame_bytes: u32) -> wit::SessionConfig {
    wit::SessionConfig {
        servers: vec![wit::ServerSpec {
            name: "rust".to_owned(),
            program: "rust-analyzer".to_owned(),
            args: Vec::new(),
            env: Vec::new(),
            extensions: vec!["rs".to_owned()],
            root_markers: vec!["Cargo.toml".to_owned()],
            initialization_options_json: None,
            settings_json: settings.map(str::to_owned),
            min_severity: wit::Severity::Warning,
        }],
        roots: vec![wit::WorkspaceRoot {
            workspace_id: "w0".to_owned(),
            path: path.to_owned(),
        }],
        quiet_millis: 150,
        baseline_budget_millis: 1_000,
        change_budget_millis: 400,
        max_frame_bytes,
    }
}

#[test]
fn a_usable_configuration_keeps_every_setting_and_each_roots_workspace_id() {
    let (lsp, roots) = lsp_config(config("/work", Some(r#"{"check":{"command":"clippy"}}"#), 4096))
        .unwrap_or_else(|_| panic!("a usable configuration"));
    assert_eq!(roots, vec![(PathBuf::from("/work"), "w0".to_owned())]);
    assert_eq!(lsp.roots, vec![PathBuf::from("/work")]);
    assert_eq!(lsp.quiet, Duration::from_millis(150));
    assert_eq!(lsp.max_frame_bytes, 4096);
    assert_eq!(lsp.servers[0].min_severity, Severity::Warning);
    assert_eq!(
        lsp.servers[0].settings,
        Some(serde_json::json!({"check": {"command": "clippy"}}))
    );
}

#[test]
fn a_relative_root_malformed_settings_or_a_zero_frame_limit_is_refused() {
    for refused in [
        config("work", None, 4096),
        config("/work", Some("{not json"), 4096),
        config("/work", None, 0),
    ] {
        assert!(matches!(lsp_config(refused), Err(wit::LspError::InvalidConfig(_))));
    }
}
