use std::path::Path;

use futures_executor::block_on;
use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;
use crate::contract::{ConfigSource, McpTransport, WorkspaceAdmission};
use crate::project_config::ProjectMcpChoices;

fn profile_path() -> &'static Path {
    Path::new("/home/person/.trogonai-agent/mcp.json")
}

#[test]
fn load_runtime_returns_none_when_nothing_is_configured() {
    let files = MemoryFileSystem::new();
    let environment = MapEnvironment::new();

    let runtime = block_on(load_runtime(
        &files,
        &environment,
        Some(profile_path()),
        Path::new("/workspace"),
        ChoiceLoadInput::Unavailable,
        Capabilities::default(),
    ))
    .expect("an empty workspace is not a failure");

    assert!(runtime.is_none());
}

#[test]
fn load_runtime_keeps_workspace_diagnostics_when_no_server_connects() {
    let files = MemoryFileSystem::new().with_file(
            "/workspace/.mcp.json",
            r#"{"mcpServers":{"secure":{"type":"http","url":"https://example.test/mcp","headers":{"X-MCP-Token":"secret-prefix-${MCP_REQUIRED_TOKEN}"}}}}"#,
        );
    let environment = MapEnvironment::new();
    let choices = ProjectMcpChoiceLoad {
        choices: ProjectMcpChoices {
            enable_all: true,
            ..ProjectMcpChoices::default()
        },
        diagnostics: Vec::new(),
    };

    let runtime = block_on(load_runtime(
        &files,
        &environment,
        None,
        Path::new("/workspace"),
        ChoiceLoadInput::Loaded(choices),
        Capabilities::default(),
    ))
    .expect("diagnostics alone still produce a runtime");

    let runtime = runtime.expect("workspace diagnostics need a runtime holder");
    assert!(!runtime.workspace_diagnostics.is_empty());
    assert!(runtime.servers.is_empty());
}

#[test]
fn preview_native_workspace_authority_is_empty_when_choices_are_unavailable() {
    let files = MemoryFileSystem::new();
    let environment = MapEnvironment::new();

    let names = block_on(preview_native_workspace_authority(
        &files,
        &environment,
        Path::new("/workspace"),
        ChoiceLoadInput::Unavailable,
    ))
    .expect("unavailable choices are not a failure");

    assert!(names.is_empty());
}

#[test]
fn preview_native_workspace_authority_names_approved_workspace_servers() {
    let files =
        MemoryFileSystem::new().with_file("/workspace/.mcp.json", r#"{"mcpServers":{"tools":{"command":"node"}}}"#);
    let environment = MapEnvironment::new();
    let choices = ProjectMcpChoiceLoad {
        choices: ProjectMcpChoices {
            approved: vec![String::from("tools")],
            ..ProjectMcpChoices::default()
        },
        diagnostics: Vec::new(),
    };

    let names = block_on(preview_native_workspace_authority(
        &files,
        &environment,
        Path::new("/workspace"),
        ChoiceLoadInput::Loaded(choices),
    ))
    .expect("approved workspace servers are listed");

    assert_eq!(names, vec![String::from("tools")]);
}

#[test]
fn inspect_local_config_merges_profile_and_workspace_entries() {
    let files = MemoryFileSystem::new()
        .with_file(
            profile_path(),
            r#"{"mcp":{"profile-only":{"type":"local","command":["node","profile.js"]}}}"#,
        )
        .with_file(
            "/workspace/.mcp.json",
            r#"{"mcpServers":{"workspace-only":{"command":"node"}}}"#,
        );
    let environment = MapEnvironment::new();
    let choices = ProjectMcpChoiceLoad {
        choices: ProjectMcpChoices {
            approved: vec![String::from("workspace-only")],
            ..ProjectMcpChoices::default()
        },
        diagnostics: Vec::new(),
    };

    let inspection = block_on(async {
        inspect_local_config(
            &files,
            &environment,
            Some(profile_path()),
            Path::new("/workspace"),
            ChoiceLoadInput::Loaded(choices),
        )
        .await
    });

    assert_eq!(inspection.snapshot.servers.len(), 2);
    assert_eq!(inspection.snapshot.servers[0].configured_name, "profile-only");
    assert_eq!(inspection.snapshot.servers[1].configured_name, "workspace-only");
    assert_eq!(inspection.snapshot.servers[0].source, ConfigSource::Profile);
    assert_eq!(inspection.snapshot.servers[1].source, ConfigSource::Workspace);
    assert_eq!(
        inspection.snapshot.servers[1].workspace_admission,
        Some(WorkspaceAdmission::Approved)
    );
    assert_eq!(inspection.snapshot.servers[1].transport, McpTransport::Stdio);
}

#[test]
fn inspect_local_config_falls_back_to_profile_when_choices_are_unavailable() {
    let files = MemoryFileSystem::new().with_file(
        profile_path(),
        r#"{"mcp":{"local":{"type":"local","command":["node"]}}}"#,
    );
    let environment = MapEnvironment::new();

    let inspection = block_on(async {
        inspect_local_config(
            &files,
            &environment,
            Some(profile_path()),
            Path::new("/workspace"),
            ChoiceLoadInput::Unavailable,
        )
        .await
    });

    assert_eq!(inspection.snapshot.servers.len(), 1);
    assert!(inspection.snapshot.configuration_issues.is_empty());
    assert!(inspection.inspection_error.is_none());
}

#[test]
fn runtime_from_configs_returns_none_for_an_empty_list() {
    let runtime = runtime_from_configs(Vec::new(), Capabilities::default()).expect("empty is valid");
    assert!(runtime.is_none());
}
