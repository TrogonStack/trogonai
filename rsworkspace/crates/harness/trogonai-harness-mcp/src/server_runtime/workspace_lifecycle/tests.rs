use super::*;
use crate::contract::ConfigScope;
use crate::project_config::config_retains_workspace_authority;
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::server::NoLegacyUrlWaiters;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, OfflineTransport};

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
fn revoking_workspace_authority_leaves_profile_servers() {
    let mut runtime = McpRuntime::new(crate::elicitation::Capabilities::default());
    runtime
        .servers
        .push(McpServer::configured(workspace("docs", WorkspaceAdmission::Approved)));
    runtime.servers.push(McpServer::configured(McpServerConfig {
        name: "profile".to_owned(),
        ..McpServerConfig::default()
    }));

    assert!(revoke_workspace_except_names(&mut runtime, &[]));
    assert!(runtime.servers[0].retiring);
    assert!(!runtime.servers[1].retiring);
}

#[test]
fn pending_workspace_names_only_list_enabled_pending_entries() {
    let servers = vec![
        McpServer::configured(workspace("docs", WorkspaceAdmission::Pending)),
        McpServer::configured({
            let mut config = workspace("off", WorkspaceAdmission::Pending);
            config.enabled = false;
            config
        }),
    ];

    assert_eq!(pending_workspace_names(&servers), vec!["docs"]);
    assert!(has_pending_workspace(&servers));
}

#[test]
fn draining_retired_servers_removes_only_marked_entries() {
    let http = OfflineTransport;
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let mut servers = vec![
        McpServer::configured(McpServerConfig::named("stay")),
        McpServer::configured(McpServerConfig::named("go")),
    ];
    servers[1].mark_retiring();

    futures_executor::block_on(drain_retired_servers(
        &mut servers,
        &NoLegacyUrlWaiters,
        PostSeams {
            http: &http,
            clock: &clock,
            timer: &timer,
        },
    ));

    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0].config.name, "stay");
}

#[test]
fn authority_reduction_matches_startup_admission() {
    let current = workspace("docs", WorkspaceAdmission::Approved);
    let next = vec![workspace("docs", WorkspaceAdmission::Rejected)];

    assert!(!config_retains_workspace_authority(&current, &next, Phase::All));
}
