use super::*;
use trogonai_harness_mcp::contract::{ConfigScope, ConfigSource, McpTransport};

#[test]
fn status_and_doctor_share_the_same_side_effect_free_mcp_contract() {
    let server = ConfiguredServerSnapshot {
        configured_name: "project-docs".to_owned(),
        source: ConfigSource::Workspace,
        scope: ConfigScope::Profile,
        workspace_admission: Some(WorkspaceAdmission::Pending),
        required: false,
        transport: McpTransport::Http,
    };
    let issue = ConfigurationIssue {
        message: "broken entry was ignored".to_owned(),
    };
    let snapshot = McpLocalSnapshot {
        servers: std::slice::from_ref(&server),
        configuration_issues: std::slice::from_ref(&issue),
        inspection_error: None,
    };

    let mut status_text = String::new();
    snapshot.write_text(&mut status_text, "status");
    assert!(status_text.contains(
            "[status] mcp_server=project-docs source=workspace scope=profile admission=pending transport=http connection=not_checked authentication=not_checked"
        ));

    let mut status_json = String::new();
    snapshot.write_json(&mut status_json);
    assert!(status_json.starts_with(r#"{"connection_check":"not_checked","servers":["#));
    assert!(status_json.contains(r#""connection":"not_checked""#));
    assert!(status_json.contains("broken entry was ignored"));

    let mut doctor_text = String::new();
    snapshot.write_text(&mut doctor_text, "doctor");
    assert!(doctor_text.contains("[doctor] mcp_connection_check=not_checked"));
}
