use trogonai_harness_mcp::contract::WorkspaceAdmission;

use super::*;

fn workspace_server(name: &str, admission: WorkspaceAdmission) -> ServerConfig {
    ServerConfig {
        name: name.to_owned(),
        source: ConfigSource::Workspace,
        workspace_admission: Some(admission),
        command: Some("/bin/echo".into()),
        ..ServerConfig::default()
    }
}

#[test]
fn a_workspace_server_loses_authority_when_it_disappears_from_the_next_list() {
    let current = workspace_server("docs", WorkspaceAdmission::Approved);
    assert!(!config_retains_workspace_authority(&current, &[], Phase::AcpStartup));
}

#[test]
fn a_workspace_server_keeps_authority_when_the_next_list_still_connects_it() {
    let current = workspace_server("docs", WorkspaceAdmission::Approved);
    let next = vec![workspace_server("docs", WorkspaceAdmission::Approved)];
    assert!(config_retains_workspace_authority(&current, &next, Phase::AcpStartup));
}
