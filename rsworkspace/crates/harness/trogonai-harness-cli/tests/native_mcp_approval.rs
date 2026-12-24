//! Bulk approval must retain the scope the person could inspect.
#![allow(clippy::unwrap_used)]

use std::process::Command;

use serde_json::{Value, json};
use trogonai_harness_mcp::contract::{ConfigScope, WorkspaceAdmission};
use trogonai_harness_mcp::project_config::{parse_choices, parse_workspace_json};

use terminal_acceptance_tests::private_modes;

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/pty_harness.rs"]
mod pty_harness_tests;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance_tests as terminal_acceptance;
use trogonai_harness_mcp::project_config::resolve_admission;

#[test]
fn approve_all_does_not_trust_servers_added_after_the_command() {
    let profile = terminal_acceptance_tests::Profile::new("mcp-approval-snapshot", None, false);
    let mut workspace = json!({"mcpServers": {
        "alpha": {"command":"never-start-this-fixture"},
        "beta": {"command":"never-start-this-fixture"}
    }});
    std::fs::write(profile.workspace().join(".mcp.json"), workspace.to_string()).unwrap();
    let choices = approve(&profile);
    workspace["mcpServers"]["gamma"] = json!({"command":"never-start-this-fixture"});
    std::fs::write(profile.workspace().join(".mcp.json"), workspace.to_string()).unwrap();
    let loaded = parse_workspace_json(
        &std::fs::read_to_string(profile.workspace().join(".mcp.json")).unwrap(),
        ConfigScope::Workspace,
        &choices,
    );
    assert!(loaded.diagnostics.is_empty());
    assert_eq!(loaded.configs.len(), 3);
    for config in loaded.configs {
        assert_eq!(
            config.workspace_admission,
            Some(if config.name == "gamma" {
                WorkspaceAdmission::Pending
            } else {
                WorkspaceAdmission::Approved
            }),
            "{}",
            config.name
        );
    }
    assert!(!choices.enable_all, "approval must not grant future server names");
}

#[test]
fn approval_snapshot_preserves_rejections_and_profile_precedence_without_expanding_templates() {
    let profile = terminal_acceptance_tests::Profile::new("mcp-approval-authority", None, false);
    private_modes::write_private(
        profile.home().join(".trogonai-agent/mcp.json"),
        json!({"mcp":{"shadow":{"command":"never-start-this-fixture"}}}).to_string(),
    )
    .unwrap();
    let mut settings: Value =
        serde_json::from_slice(&std::fs::read(profile.home().join(".trogonai-agent/settings.json")).unwrap()).unwrap();
    let root = profile.workspace().to_str().unwrap().to_owned();
    settings["workspaces"] = json!({root:{"enableAllProjectMcpServers":true,"disabledMcpjsonServers":["rejected"]}});
    private_modes::write_private(
        profile.home().join(".trogonai-agent/settings.json"),
        settings.to_string(),
    )
    .unwrap();
    std::fs::write(
        profile.workspace().join(".mcp.json"),
        json!({"mcpServers":{
            "alpha":{"command":"never-start-this-fixture"},
            "shadow":{"command":"never-start-this-fixture"},
            "rejected":{"command":"never-start-this-fixture"},
            "templated":{"command":"${UNAVAILABLE_APPROVAL_TEMPLATE}"}
        }})
        .to_string(),
    )
    .unwrap();
    let choices = approve(&profile);
    assert!(!choices.enable_all);
    assert_eq!(resolve_admission("alpha", &choices), WorkspaceAdmission::Approved);
    assert_eq!(resolve_admission("templated", &choices), WorkspaceAdmission::Approved);
    assert_eq!(resolve_admission("shadow", &choices), WorkspaceAdmission::Pending);
    assert_eq!(resolve_admission("rejected", &choices), WorkspaceAdmission::Rejected);
    assert_eq!(resolve_admission("gamma", &choices), WorkspaceAdmission::Pending);
}

fn approve(profile: &terminal_acceptance_tests::Profile) -> trogonai_harness_mcp::project_config::ProjectMcpChoices {
    let output = Command::new(agent_binary::path())
        .args(["mcp", "trust", "approve-all"])
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .current_dir(profile.workspace())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let settings: Value =
        serde_json::from_slice(&std::fs::read(profile.home().join(".trogonai-agent/settings.json")).unwrap()).unwrap();
    let root = profile.workspace().to_str().unwrap().to_owned();
    parse_choices(settings["workspaces"].get(&root), &mut Vec::new()).unwrap()
}
