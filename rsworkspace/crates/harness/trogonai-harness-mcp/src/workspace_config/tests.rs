use std::path::Path;

use futures_executor::block_on;
use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;
use crate::contract::{ConfigSource, WorkspaceAdmission};

#[test]
fn a_missing_workspace_file_configures_nothing() {
    let files = MemoryFileSystem::new();
    let environment = MapEnvironment::new();

    let result = block_on(load(
        &files,
        &environment,
        Path::new("/workspace"),
        ConfigScope::Workspace,
        ProjectMcpChoices::default(),
    ))
    .expect("a missing file is not a failure");

    assert!(result.configs.is_empty());
    assert!(result.diagnostics.is_empty());
}

#[test]
fn an_unreadable_file_becomes_one_invalid_entry_diagnostic() {
    let files = MemoryFileSystem::new().with_bytes("/workspace/.mcp.json", vec![0xff, 0xfe]);
    let environment = MapEnvironment::new();

    let result = block_on(load(
        &files,
        &environment,
        Path::new("/workspace"),
        ConfigScope::Workspace,
        ProjectMcpChoices::default(),
    ))
    .expect("invalid UTF-8 is surfaced as a diagnostic");

    assert!(result.configs.is_empty());
    assert_eq!(result.diagnostics.len(), 1);
    assert_eq!(result.diagnostics[0].cause, WorkspaceDiagnosticCause::InvalidEntry);
}

#[test]
fn approved_entries_are_expanded_from_the_process_environment() {
    let files = MemoryFileSystem::new().with_file(
        "/workspace/.mcp.json",
        r#"{"mcpServers":{"tools":{"command":"${COMMAND}"}}}"#,
    );
    let environment = MapEnvironment::new().with("COMMAND", "node");
    let choices = ProjectMcpChoices {
        approved: vec![String::from("tools")],
        ..ProjectMcpChoices::default()
    };

    let result = block_on(load(
        &files,
        &environment,
        Path::new("/workspace"),
        ConfigScope::Workspace,
        choices,
    ))
    .expect("the document is read");

    assert_eq!(result.configs.len(), 1);
    assert_eq!(result.configs[0].command.as_deref(), Some("node"));
    assert_eq!(result.configs[0].source, ConfigSource::Workspace);
    assert_eq!(
        result.configs[0].workspace_admission,
        Some(WorkspaceAdmission::Approved)
    );
}
