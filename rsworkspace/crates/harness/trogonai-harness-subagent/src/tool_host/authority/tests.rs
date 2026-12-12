use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::{
    PermissionAction, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_permissions::{PermissionRule, PermissionRuleSet, SessionGrants, SessionPermissions};
use trogonai_harness_tooling::modes::{Mode, Modes, ReadOnlyTools};
use trogonai_harness_tooling::registry::Registry;
use trogonai_harness_types::{ModeId, ToolName};

use crate::authority::{HostAuthority, HostAuthorityInput};

use super::{CapabilityPolicy, HostCapabilities, ModePolicy, admitted_tool_names, capture_host_authority};

struct Registered(ToolSpec);

#[async_trait(?Send)]
impl Tool for Registered {
    fn spec(&self) -> &ToolSpec {
        &self.0
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }
}

fn tool(raw: &str) -> ToolName {
    ToolName::new(raw).expect("a static tool name")
}

fn mode_id(raw: &str) -> ModeId {
    ModeId::new(raw).expect("a static mode id")
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    for raw in ["inspect", "list_files", "mutate"] {
        registry
            .register(Arc::new(Registered(ToolSpec {
                name: tool(raw),
                description: "Inspect".to_owned(),
                input_schema: serde_json::json!({}),
                risk: ToolRisk::ReadOnly,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            })))
            .expect("distinct tool names");
    }
    registry
}

fn modes() -> Modes {
    Modes::new(
        mode_id("full"),
        ReadOnlyTools::only([tool("inspect"), tool("list_files")]),
        [
            Mode::new(mode_id("full"), "Full"),
            Mode::new(mode_id("inspect"), "Inspect").reading_only(),
        ],
    )
}

fn blanket_deny(permission: &str) -> PermissionRuleSet {
    PermissionRuleSet::new(vec![PermissionRule::new(permission, "*", PermissionAction::Deny)])
}

fn unrestricted() -> HostCapabilities {
    HostCapabilities {
        integrations: Vec::new(),
        rules: PermissionRuleSet::default(),
        grants: SessionGrants::new(),
        permission_state: SessionPermissions::default(),
        mcp_view: None,
    }
}

#[test]
fn an_unnarrowed_policy_admits_every_registered_tool() {
    let tools = registry();

    assert_eq!(
        admitted_tool_names(
            CapabilityPolicy {
                tools: &tools,
                mode: ModePolicy::Full,
            },
            &PermissionRuleSet::default(),
        ),
        [tool("inspect"), tool("list_files"), tool("mutate")]
    );
}

#[test]
fn a_read_only_mode_drops_the_tool_that_mutates() {
    let tools = registry();
    let modes = modes();
    let inspect = mode_id("inspect");

    assert_eq!(
        admitted_tool_names(
            CapabilityPolicy {
                tools: &tools,
                mode: ModePolicy::Active {
                    modes: &modes,
                    id: &inspect,
                },
            },
            &PermissionRuleSet::default(),
        ),
        [tool("inspect"), tool("list_files")]
    );
}

#[test]
fn a_rule_denying_every_target_of_a_tool_drops_the_tool_itself() {
    let tools = registry();

    assert_eq!(
        admitted_tool_names(
            CapabilityPolicy {
                tools: &tools,
                mode: ModePolicy::Full,
            },
            &blanket_deny("list_files"),
        ),
        [tool("inspect"), tool("mutate")],
        "advertising a tool no target of which could run wastes a turn"
    );
}

#[test]
fn the_mode_and_the_rules_narrow_the_same_list_independently() {
    let tools = registry();
    let modes = modes();
    let inspect = mode_id("inspect");

    assert_eq!(
        admitted_tool_names(
            CapabilityPolicy {
                tools: &tools,
                mode: ModePolicy::Active {
                    modes: &modes,
                    id: &inspect,
                },
            },
            &blanket_deny("list_files"),
        ),
        [tool("inspect")],
        "the mode dropped mutate and the blanket deny dropped list_files"
    );
}

#[test]
fn an_id_no_configured_mode_answers_to_narrows_nothing() {
    let tools = registry();
    let modes = modes();
    let forgotten = mode_id("removed-last-week");

    assert_eq!(
        admitted_tool_names(
            CapabilityPolicy {
                tools: &tools,
                mode: ModePolicy::Active {
                    modes: &modes,
                    id: &forgotten,
                },
            },
            &PermissionRuleSet::default(),
        ),
        [tool("inspect"), tool("list_files"), tool("mutate")],
        "a mode deleted from the configuration must not become the strictest one"
    );
}

#[test]
fn the_capture_freezes_the_narrowed_list_rather_than_the_registered_one() {
    let tools = registry();
    let modes = modes();
    let inspect = mode_id("inspect");
    let capabilities = HostCapabilities {
        integrations: vec![tool("mcp__example")],
        rules: blanket_deny("list_files"),
        ..unrestricted()
    };
    let policy = CapabilityPolicy {
        tools: &tools,
        mode: ModePolicy::Active {
            modes: &modes,
            id: &inspect,
        },
    };

    let captured = capture_host_authority(policy, capabilities.clone());
    let narrowed = HostAuthority::capture(HostAuthorityInput {
        tools: vec![tool("inspect")],
        integrations: capabilities.integrations,
        rules: capabilities.rules,
        grants: capabilities.grants,
        permission_state: capabilities.permission_state,
        mcp_view: capabilities.mcp_view,
    })
    .reading_through(modes.read_only_tools().clone());

    assert_eq!(
        captured, narrowed,
        "a tool filtered out after the capture would leave two authorities \
             claiming one generation"
    );
}

#[test]
fn a_capture_keeps_for_reading_exactly_what_the_read_only_mode_admits() {
    let modes = modes();
    let full = mode_id("full");

    assert_eq!(
        ModePolicy::Active {
            modes: &modes,
            id: &full,
        }
        .read_only_tools(),
        ReadOnlyTools::only([tool("inspect"), tool("list_files")]),
        "the session's own mode is not read-only, yet a read-only child still \
             keeps what plan mode would"
    );
    assert_eq!(
        ModePolicy::Full.read_only_tools(),
        ReadOnlyTools::none(),
        "a host with no modes never said which tools read"
    );
}
