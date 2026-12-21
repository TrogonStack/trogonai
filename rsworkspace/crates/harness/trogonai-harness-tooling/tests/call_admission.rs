#![allow(clippy::expect_used)]

//! What admission learns about a call from the registry alone.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::{
    ApprovalPolicy, PermissionName, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_tooling::{CallAdmission, CallPermissionIdentity, RUN_COMMAND_TOOL, Registry};
use trogonai_harness_types::ToolName;

/// A tool that is nothing but the answers admission asks it for.
struct Declared {
    spec: ToolSpec,
    requires_approval: bool,
    approval_policy: ApprovalPolicy,
    command_action: Option<&'static str>,
    always_command: bool,
    reading_actions: &'static [&'static str],
}

impl Declared {
    fn new(name: &str) -> Self {
        Self {
            spec: ToolSpec {
                name: name_of(name),
                description: String::new(),
                input_schema: serde_json::json!({}),
                risk: ToolRisk::ReadOnly,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
            requires_approval: false,
            approval_policy: ApprovalPolicy::Standard,
            command_action: None,
            always_command: false,
            reading_actions: &[],
        }
    }

    fn targeting(mut self, target: PermissionTarget) -> Self {
        self.spec.permission_target = target;
        self
    }

    fn asking_first(mut self) -> Self {
        self.requires_approval = true;
        self
    }

    fn approved_by(mut self, policy: ApprovalPolicy) -> Self {
        self.approval_policy = policy;
        self
    }

    fn capturing(mut self, action: &'static str, reading: &'static [&'static str]) -> Self {
        self.command_action = Some(action);
        self.reading_actions = reading;
        self
    }

    fn filed_under(mut self, category: &str) -> Self {
        self.spec.permission_category = Some(PermissionName::new(category));
        self
    }

    fn always_a_command(mut self) -> Self {
        self.always_command = true;
        self
    }

    fn into_tool(self) -> Arc<dyn Tool> {
        Arc::new(self)
    }
}

#[async_trait(?Send)]
impl Tool for Declared {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }

    fn requires_approval(&self) -> bool {
        self.requires_approval
    }

    fn approval_policy(&self) -> ApprovalPolicy {
        self.approval_policy
    }

    fn uses_command_authority(&self, arguments: &serde_json::Value) -> bool {
        if self.always_command {
            return true;
        }
        self.command_action
            .is_some_and(|captured| action(arguments) == Some(captured))
    }

    fn call_reads_only(&self, arguments: &serde_json::Value) -> bool {
        action(arguments).is_some_and(|action| self.reading_actions.contains(&action))
    }
}

fn action(arguments: &serde_json::Value) -> Option<&str> {
    arguments.get("action")?.as_str()
}

fn name_of(raw: &str) -> ToolName {
    ToolName::new(raw).expect("a static tool name")
}

fn registry(tools: impl IntoIterator<Item = Arc<dyn Tool>>) -> Registry {
    let mut registry = Registry::new();
    for tool in tools {
        registry.register(tool).expect("distinct names");
    }
    registry
}

fn terminal() -> Arc<dyn Tool> {
    Declared::new("terminal")
        .asking_first()
        .capturing("exec", &["list", "read"])
        .into_tool()
}

fn arguments(action: &str) -> serde_json::Value {
    serde_json::json!({ "action": action })
}

#[test]
fn a_call_is_judged_under_the_name_and_target_the_tool_declared() {
    let registry = registry([Declared::new("read_file")
        .targeting(PermissionTarget::PathExisting)
        .into_tool()]);

    let identity = CallPermissionIdentity::of(
        &registry,
        &name_of("read_file"),
        &serde_json::json!({ "path": "notes.txt" }),
    );

    assert_eq!(identity.tool_name(), name_of("read_file"));
    assert_eq!(identity.target(), PermissionTarget::PathExisting);
    assert!(!identity.is_command());
}

#[test]
fn a_call_is_judged_under_the_category_the_tool_declared() {
    let registry = registry([
        Declared::new("write")
            .targeting(PermissionTarget::PathCreateParent)
            .filed_under("edit")
            .into_tool(),
        Declared::new("draft").into_tool(),
    ]);

    let declared = CallPermissionIdentity::of(&registry, &name_of("write"), &serde_json::json!({ "path": "a.txt" }));
    assert_eq!(declared.tool_name(), name_of("write"));
    assert_eq!(PermissionName::for_tool(&declared).as_str(), "edit");

    let undeclared = CallPermissionIdentity::of(&registry, &name_of("draft"), &serde_json::json!({}));
    assert_eq!(PermissionName::for_tool(&undeclared).as_str(), "draft");
}

#[test]
fn a_command_is_filed_under_the_shell_whatever_its_tool_declares() {
    let registry = registry([Declared::new("browser_shell")
        .always_a_command()
        .filed_under("browser")
        .into_tool()]);

    let identity = CallPermissionIdentity::of(
        &registry,
        &name_of("browser_shell"),
        &serde_json::json!({ "command": "ls" }),
    );

    assert!(identity.is_command());
    assert_eq!(PermissionName::for_tool(&identity).as_str(), "bash");
}

#[test]
fn a_name_nothing_answers_to_is_judged_under_itself() {
    let identity = CallPermissionIdentity::of(
        &registry([]),
        &name_of("nobody_registered_this"),
        &serde_json::json!({}),
    );

    assert_eq!(identity.tool_name(), name_of("nobody_registered_this"));
    assert_eq!(identity.target(), PermissionTarget::ToolName);
}

#[test]
fn a_tool_asked_to_run_a_command_is_judged_as_the_shell() {
    let registry = registry([terminal()]);

    let identity = CallPermissionIdentity::of(&registry, &name_of("terminal"), &arguments("exec"));

    assert!(identity.is_command());
    assert_eq!(identity.tool_name(), name_of(RUN_COMMAND_TOOL));
    assert_eq!(identity.target(), PermissionTarget::CommandCwd);
}

#[test]
fn the_same_tool_asked_for_anything_else_is_judged_as_itself() {
    let registry = registry([terminal()]);

    let identity = CallPermissionIdentity::of(&registry, &name_of("terminal"), &arguments("list"));

    assert!(!identity.is_command());
    assert_eq!(identity.tool_name(), name_of("terminal"));
    assert_eq!(identity.target(), PermissionTarget::ToolName);
}

#[test]
fn a_tool_whose_every_call_is_a_command_needs_no_action_to_say_so() {
    let registry = registry([Declared::new("browser_shell").always_a_command().into_tool()]);

    let identity = CallPermissionIdentity::of(
        &registry,
        &name_of("browser_shell"),
        &serde_json::json!({ "command": "ls" }),
    );

    assert!(identity.is_command());
    assert_eq!(identity.tool_name(), name_of(RUN_COMMAND_TOOL));
}

#[test]
fn a_tool_that_says_nothing_extra_is_settled_the_standard_way() {
    let registry = registry([Declared::new("list_files").into_tool()]);

    let admission = CallAdmission::of(&registry, &name_of("list_files"), &serde_json::json!({}));

    assert!(admission.is_registered());
    assert!(!admission.requires_approval());
    assert_eq!(admission.approval_policy(), ApprovalPolicy::Standard);
    assert!(!admission.reads_only());
}

#[test]
fn a_tool_that_wants_a_person_to_decide_says_so() {
    let registry = registry([Declared::new("delete_file").asking_first().into_tool()]);

    let admission = CallAdmission::of(
        &registry,
        &name_of("delete_file"),
        &serde_json::json!({ "path": "notes.txt" }),
    );

    assert!(admission.requires_approval());
}

#[test]
fn a_tool_no_rule_may_settle_carries_that_policy() {
    let registry = registry([
        Declared::new("open_file")
            .approved_by(ApprovalPolicy::AutoDenyOnAsk)
            .into_tool(),
        Declared::new("vision").approved_by(ApprovalPolicy::AskOnly).into_tool(),
    ]);

    let opened = CallAdmission::of(&registry, &name_of("open_file"), &serde_json::json!({}));
    let seen = CallAdmission::of(&registry, &name_of("vision"), &serde_json::json!({}));

    assert_eq!(opened.approval_policy(), ApprovalPolicy::AutoDenyOnAsk);
    assert_eq!(seen.approval_policy(), ApprovalPolicy::AskOnly);
}

#[test]
fn an_action_that_only_looks_is_read_only_and_an_exec_is_not() {
    let registry = registry([terminal()]);

    let listing = CallAdmission::of(&registry, &name_of("terminal"), &arguments("list"));
    let running = CallAdmission::of(&registry, &name_of("terminal"), &arguments("exec"));

    assert!(listing.reads_only());
    assert!(!running.reads_only());
    assert!(running.identity().is_command());
}

#[test]
fn a_call_to_nothing_has_no_contract_to_enforce() {
    let admission = CallAdmission::of(
        &registry([]),
        &name_of("nobody_registered_this"),
        &serde_json::json!({}),
    );

    assert!(!admission.is_registered());
    assert!(!admission.requires_approval());
    assert_eq!(admission.approval_policy(), ApprovalPolicy::Standard);
    assert!(!admission.reads_only());
}

#[test]
fn a_tool_that_only_reads_is_still_not_a_read_only_call() {
    let registry = registry([Declared::new("read_file").asking_first().into_tool()]);

    let admission = CallAdmission::of(
        &registry,
        &name_of("read_file"),
        &serde_json::json!({ "path": "notes.txt" }),
    );

    assert_eq!(admission.identity().target(), PermissionTarget::ToolName);
    assert!(!admission.reads_only());
    assert!(admission.requires_approval());
}
