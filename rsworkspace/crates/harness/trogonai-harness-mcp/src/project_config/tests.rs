use super::*;
use crate::config_file::{load_config_from_json, parse_profile_document};
use crate::contract::McpTransport;
use trogonai_harness_host::env::MapEnvironment;

fn workspace(name: &str, admission: WorkspaceAdmission) -> McpServerConfig {
    McpServerConfig {
        name: name.to_owned(),
        source: ConfigSource::Workspace,
        scope: ConfigScope::Workspace,
        workspace_admission: Some(admission),
        ..McpServerConfig::default()
    }
}

#[test]
fn authority_is_kept_while_the_same_workspace_name_still_connects() {
    let current = workspace("docs", WorkspaceAdmission::Approved);
    let next = vec![workspace("docs", WorkspaceAdmission::Approved)];

    assert!(config_retains_workspace_authority(&current, &next, Phase::All));
}

#[test]
fn authority_is_lost_when_an_approved_workspace_server_is_rejected() {
    let current = workspace("docs", WorkspaceAdmission::Approved);
    let next = vec![workspace("docs", WorkspaceAdmission::Rejected)];

    assert!(!config_retains_workspace_authority(&current, &next, Phase::All));
}

#[test]
fn profile_servers_are_outside_workspace_authority_checks() {
    let current = McpServerConfig {
        source: ConfigSource::Profile,
        ..McpServerConfig::default()
    };

    assert!(config_retains_workspace_authority(&current, &[], Phase::All));
}

#[test]
fn workspace_diagnostics_name_the_server_and_the_cause() {
    let diagnostic = WorkspaceDiagnostic {
        server_name: Some("docs".to_owned()),
        environment_variable: None,
        environment_field: None,
        cause: WorkspaceDiagnosticCause::InvalidEntry,
    };
    assert_eq!(
        render_workspace_diagnostic(&diagnostic),
        ".mcp.json server 'docs' was skipped: invalid_entry."
    );

    let missing = WorkspaceDiagnostic {
        server_name: Some("docs".to_owned()),
        environment_variable: Some("DOCS_TOKEN".to_owned()),
        environment_field: Some(WorkspaceEnvironmentField::HttpHeader),
        cause: WorkspaceDiagnosticCause::MissingEnvironmentVariable,
    };
    assert_eq!(
        render_workspace_diagnostic(&missing),
        ".mcp.json server 'docs' field http_header requires environment variable 'DOCS_TOKEN'; set it or use ${DOCS_TOKEN:-default}."
    );
}

#[test]
fn workspace_parsing_stamps_optional_credential_isolated_configs() {
    let json = r#"{"mcpServers":{"local":{"command":"node","args":["server.js"],"required":true},"remote":{"type":"http","url":"https://example.test/mcp"}}}"#;
    let result = parse_workspace_json(json, ConfigScope::Workspace, &ProjectMcpChoices::default());

    assert_eq!(result.configs.len(), 2);
    for config in &result.configs {
        assert_eq!(config.source, ConfigSource::Workspace);
        assert_eq!(config.scope, ConfigScope::Workspace);
        assert!(!config.required);
        assert!(!config.allow_stored_credentials);
        assert_eq!(config.workspace_admission, Some(WorkspaceAdmission::Pending));
    }
}

#[test]
fn workspace_template_expansion_is_explicit_bounded_and_deterministic() {
    let environment = MapEnvironment::new().with("SET", "value").with("EMPTY", "");

    let cases = [
        ("plain", "plain"),
        ("before-${SET}-after", "before-value-after"),
        ("${MISSING:-fallback}", "fallback"),
        ("${EMPTY:-fallback}", ""),
        ("${SET}/${SET}", "value/value"),
    ];
    for (input, expected) in cases {
        let mut budget = WorkspaceExpansionBudget::new();
        match expand_workspace_template(input, &environment, &mut budget) {
            WorkspaceTemplateExpansion::Expanded(value) => assert_eq!(value, expected),
            _ => panic!("expected expansion for {input}"),
        }
    }

    let mut budget = WorkspaceExpansionBudget::new();
    match expand_workspace_template("Bearer ${REQUIRED}", &environment, &mut budget) {
        WorkspaceTemplateExpansion::Missing(name) => assert_eq!(name, "REQUIRED"),
        _ => panic!("expected a missing variable"),
    }

    let mut budget = WorkspaceExpansionBudget::new();
    assert_eq!(
        expand_workspace_template("${NOT-CLOSED", &environment, &mut budget),
        WorkspaceTemplateExpansion::Invalid
    );
}

#[test]
fn workspace_environment_diagnostics_isolate_entries_and_profile_values_stay_literal() {
    let environment = MapEnvironment::new().with("COMMAND", "node");
    let choices = ProjectMcpChoices {
        approved: vec![String::from("good"), String::from("bad")],
        ..ProjectMcpChoices::default()
    };
    let workspace = parse_workspace_json_with_environment(
        r#"{"mcpServers":{"good":{"command":"${COMMAND}"},"bad":{"command":"${REQUIRED}"}}}"#,
        ConfigScope::Workspace,
        &choices,
        &environment,
    );

    assert_eq!(workspace.configs.len(), 1);
    assert_eq!(workspace.configs[0].command.as_deref(), Some("node"));
    assert_eq!(workspace.diagnostics.len(), 1);
    assert_eq!(
        workspace.diagnostics[0].cause,
        WorkspaceDiagnosticCause::MissingEnvironmentVariable
    );
    assert_eq!(
        workspace.diagnostics[0].environment_field,
        Some(WorkspaceEnvironmentField::Command)
    );
    assert_eq!(
        workspace.diagnostics[0].environment_variable.as_deref(),
        Some("REQUIRED")
    );

    let profile =
        parse_profile_document(r#"{"mcp":{"literal":{"command":"${COMMAND}"}}}"#).expect("profile parse succeeds");
    assert_eq!(profile.configs[0].command.as_deref(), Some("${COMMAND}"));
}

#[test]
fn a_workspace_streamable_http_entry_reads_as_http() {
    let workspace = parse_workspace_json(
        r#"{"mcpServers":{"web":{"type":"streamable-http","url":"https://w.example/mcp"}}}"#,
        ConfigScope::Workspace,
        &ProjectMcpChoices::default(),
    );

    assert_eq!(workspace.configs.len(), 1);
    assert_eq!(workspace.configs[0].transport, McpTransport::Http);
    assert!(workspace.diagnostics.is_empty());
}

#[test]
fn workspace_environment_expansion_requires_approved_admission() {
    let environment = MapEnvironment::new().with("COMMAND", "node").with("VALUE", "expanded");
    let workspace = parse_workspace_json_with_environment(
        concat!(
            r#"{"mcpServers":{"local":{"command":"${COMMAND}","args":["${VALUE}"],"#,
            r#""env":{"TOKEN":"${VALUE}"}},"remote":{"type":"http","url":"https://example.test/mcp","#,
            r#""headers":{"Authorization":"Bearer ${VALUE}"}}}}"#,
        ),
        ConfigScope::Workspace,
        &ProjectMcpChoices::default(),
        &environment,
    );

    assert_eq!(workspace.configs.len(), 2);
    assert_eq!(workspace.configs[0].command.as_deref(), Some("${COMMAND}"));
    assert_eq!(workspace.configs[0].args[0], "${VALUE}");
    assert_eq!(workspace.configs[0].env[0].value, "${VALUE}");
    assert_eq!(workspace.configs[1].headers[0].value, "Bearer ${VALUE}");
    assert!(workspace.diagnostics.is_empty());
}

#[test]
fn workspace_authorization_header_expansion_does_not_broaden_profile_headers() {
    let environment = MapEnvironment::new().with("TOKEN", "secret");
    let choices = ProjectMcpChoices {
        approved: vec![String::from("remote")],
        ..ProjectMcpChoices::default()
    };
    let workspace = parse_workspace_json_with_environment(
        r#"{"mcpServers":{"remote":{"type":"http","url":"https://example.test/mcp","headers":{"Authorization":"Bearer ${TOKEN}"}}}}"#,
        ConfigScope::Workspace,
        &choices,
        &environment,
    );

    assert_eq!(workspace.configs.len(), 1);
    assert_eq!(workspace.configs[0].headers[0].value, "Bearer secret");
    assert!(load_config_from_json(
            r#"{"mcp":{"remote":{"type":"http","url":"https://example.test/mcp","headers":{"Authorization":"Bearer ${TOKEN}"}}}}"#
        )
        .is_err());
}

#[test]
fn workspace_parsing_isolates_invalid_entries() {
    let json = r#"{"mcpServers":{"good":{"command":["node","server.js"]},"bad":{"command":3}}}"#;
    let result = parse_workspace_json(json, ConfigScope::Workspace, &ProjectMcpChoices::default());

    assert_eq!(result.configs.len(), 1);
    assert_eq!(result.configs[0].name, "good");
    assert_eq!(result.diagnostics.len(), 1);
    assert_eq!(result.diagnostics[0].server_name.as_deref(), Some("bad"));
}

#[test]
fn resolve_admission_honors_rejection_over_approval() {
    let choices = ProjectMcpChoices {
        enable_all: true,
        approved: vec![String::from("alpha"), String::from("beta")],
        rejected: vec![String::from("alpha")],
    };

    assert_eq!(resolve_admission("alpha", &choices), WorkspaceAdmission::Rejected);
    assert_eq!(resolve_admission("beta", &choices), WorkspaceAdmission::Approved);
    assert_eq!(resolve_admission("gamma", &choices), WorkspaceAdmission::Approved);
}

#[test]
fn choice_transitions_are_normalized_and_reject_precedence_is_stable() {
    let current = ProjectMcpChoices {
        enable_all: true,
        approved: vec![String::from("alpha"), String::from("beta")],
        rejected: vec![String::from("gamma")],
    };
    let rejected = apply_action(&current, ProjectMcpAction::Reject("alpha".to_owned()));
    assert!(rejected.authority_reduced);
    assert_eq!(
        resolve_admission("alpha", &rejected.choices),
        WorkspaceAdmission::Rejected
    );
    assert_eq!(
        resolve_admission("beta", &rejected.choices),
        WorkspaceAdmission::Approved
    );

    let approved = apply_action(&rejected.choices, ProjectMcpAction::Approve("alpha".to_owned()));
    assert!(!approved.authority_reduced);
    assert_eq!(
        resolve_admission("alpha", &approved.choices),
        WorkspaceAdmission::Approved
    );
}

#[test]
fn native_merge_keeps_the_primary_whole_entry() {
    let primary = vec![ServerConfig {
        name: String::from("same"),
        command: Some(String::from("profile")),
        ..ServerConfig::default()
    }];
    let workspace = vec![
        ServerConfig {
            name: String::from("same"),
            source: ConfigSource::Workspace,
            scope: ConfigScope::Workspace,
            command: Some(String::from("workspace")),
            workspace_admission: Some(WorkspaceAdmission::Approved),
            ..ServerConfig::default()
        },
        ServerConfig {
            name: String::from("only"),
            source: ConfigSource::Workspace,
            scope: ConfigScope::Workspace,
            command: Some(String::from("workspace")),
            workspace_admission: Some(WorkspaceAdmission::Approved),
            ..ServerConfig::default()
        },
    ];
    let merged = merge_native(primary, workspace);

    assert_eq!(merged.len(), 2);
    assert_eq!(merged[0].command.as_deref(), Some("profile"));
    assert_eq!(merged[1].name, "only");
}

#[test]
fn acp_primary_duplicates_remain_ordered_while_workspace_collisions_are_excluded() {
    let mut output = vec![
        ServerConfig {
            name: String::from("same"),
            source: ConfigSource::Acp,
            scope: ConfigScope::AcpSession,
            command: Some(String::from("one")),
            ..ServerConfig::default()
        },
        ServerConfig {
            name: String::from("same"),
            source: ConfigSource::Acp,
            scope: ConfigScope::AcpSession,
            command: Some(String::from("two")),
            ..ServerConfig::default()
        },
    ];
    let mut workspace = vec![
        ServerConfig {
            name: String::from("same"),
            source: ConfigSource::Workspace,
            scope: ConfigScope::Workspace,
            command: Some(String::from("workspace")),
            workspace_admission: Some(WorkspaceAdmission::Pending),
            ..ServerConfig::default()
        },
        ServerConfig {
            name: String::from("only"),
            source: ConfigSource::Workspace,
            scope: ConfigScope::Workspace,
            command: Some(String::from("workspace")),
            workspace_admission: Some(WorkspaceAdmission::Pending),
            ..ServerConfig::default()
        },
    ];
    append_workspace_after_acp_primary(&mut output, &mut workspace);

    assert_eq!(output.len(), 3);
    assert_eq!(output[0].command.as_deref(), Some("one"));
    assert_eq!(output[1].command.as_deref(), Some("two"));
    assert_eq!(output[2].name, "only");
}

#[test]
fn authority_projection_detects_only_removed_workspace_names() {
    let configs = vec![
        ServerConfig {
            name: String::from("approved"),
            source: ConfigSource::Workspace,
            scope: ConfigScope::Workspace,
            workspace_admission: Some(WorkspaceAdmission::Approved),
            ..ServerConfig::default()
        },
        ServerConfig {
            name: String::from("pending"),
            source: ConfigSource::Workspace,
            scope: ConfigScope::Workspace,
            workspace_admission: Some(WorkspaceAdmission::Pending),
            ..ServerConfig::default()
        },
        ServerConfig {
            name: String::from("profile"),
            source: ConfigSource::Profile,
            scope: ConfigScope::Profile,
            ..ServerConfig::default()
        },
    ];
    let interactive = authority_names(&configs, Phase::All);
    assert_eq!(interactive, vec![String::from("approved")]);
    let headless = authority_names(&configs, Phase::AcpStartup);
    assert_eq!(headless, vec![String::from("approved")]);
}

#[test]
fn choice_parsing_drops_overlap_and_keeps_unique_names() {
    let value: Value = serde_json::from_str(
            r#"{"enabledMcpjsonServers":["alpha","overlap","alpha"],"disabledMcpjsonServers":["overlap","beta"],"enableAllProjectMcpServers":true}"#,
        )
        .expect("json");
    let mut diagnostics = Vec::new();
    let choices = parse_choices(Some(&value), &mut diagnostics).expect("choices parse");

    assert!(choices.enable_all);
    assert_eq!(choices.approved, vec![String::from("alpha")]);
    assert_eq!(choices.rejected, vec![String::from("overlap"), String::from("beta")]);
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].cause, WorkspaceDiagnosticCause::ApprovedRejectedOverlap);
    assert_eq!(diagnostics[0].server_name.as_deref(), Some("overlap"));
}
