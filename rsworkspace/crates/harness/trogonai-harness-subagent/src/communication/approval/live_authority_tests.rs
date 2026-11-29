use trogonai_harness_contracts::PermissionAction;
use trogonai_harness_permissions::PermissionRule;

use super::*;

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("a valid tool name")
}

fn root() -> WorkspaceRoot {
    WorkspaceRoot::new("/w").expect("an absolute root")
}

struct Authority {
    root_id: SessionId,
    tools: Vec<ToolName>,
    integrations: Vec<ToolName>,
    rules: PermissionRuleSet,
    grants: SessionGrants,
    mode: PermissionMode,
}

impl Authority {
    fn holding(tools: &[&str]) -> Self {
        Self {
            root_id: SessionId::new("root-id").expect("a valid session id"),
            tools: tools.iter().map(|name| tool(name)).collect(),
            integrations: Vec::new(),
            rules: PermissionRuleSet::default(),
            grants: SessionGrants::new(),
            mode: PermissionMode::Auto,
        }
    }

    fn ruled(mut self, permission: &str, pattern: &str, action: PermissionAction) -> Self {
        self.rules = PermissionRuleSet::new(vec![PermissionRule::new(
            permission.to_owned(),
            pattern.to_owned(),
            action,
        )]);
        self
    }

    fn granted(mut self, name: &str, target: &str) -> Self {
        self.grants.allow_call(&tool(name), target);
        self
    }

    const fn in_mode(mut self, mode: PermissionMode) -> Self {
        self.mode = mode;
        self
    }

    fn view(&self) -> LiveAuthority<'_> {
        LiveAuthority {
            generation: 1,
            root_id: &self.root_id,
            tools: &self.tools,
            integrations: &self.integrations,
            rules: &self.rules,
            grants: &self.grants,
            permission_mode: self.mode,
        }
    }

    fn decide(&self, name: &str, target: &str, kind: TargetKind) -> ToolAuthorityDecision {
        self.view().decide(&root(), &tool(name), &CallTarget::new(target), kind)
    }
}

#[test]
fn a_terminals_working_directory_is_judged_under_the_command_permission() {
    let authority = Authority::holding(&["terminal"]).ruled("bash", "*", PermissionAction::Deny);

    assert_eq!(
        authority.decide("terminal", "git status", TargetKind::CommandCwd),
        ToolAuthorityDecision::Deny
    );
}

#[test]
fn a_terminal_call_that_is_not_about_a_working_directory_keeps_its_own_name() {
    let authority = Authority::holding(&["terminal"]).ruled("bash", "*", PermissionAction::Deny);

    assert_eq!(
        authority.decide("terminal", "git status", TargetKind::None),
        ToolAuthorityDecision::Ask
    );
}

#[test]
fn only_the_terminal_is_respelled_so_another_tool_naming_a_working_directory_keeps_its_name() {
    let authority = Authority::holding(&["shell_pane"]).ruled("bash", "*", PermissionAction::Deny);

    assert_eq!(
        authority.decide("shell_pane", "git status", TargetKind::CommandCwd),
        ToolAuthorityDecision::Ask
    );
}

#[test]
fn a_tool_the_child_does_not_have_is_unavailable_before_any_rule_is_read() {
    let authority = Authority::holding(&["read_file"]).ruled("*", "*", PermissionAction::Allow);

    assert_eq!(
        authority.decide("write_file", "src/main.rs", TargetKind::ExistingPath),
        ToolAuthorityDecision::Unavailable
    );
}

#[test]
fn a_tool_the_child_does_not_have_is_unavailable_even_when_nothing_is_being_asked() {
    let authority = Authority::holding(&["read_file"]).in_mode(PermissionMode::Yolo);

    assert_eq!(
        authority.decide("write_file", "src/main.rs", TargetKind::ExistingPath),
        ToolAuthorityDecision::Unavailable
    );
    assert_eq!(
        authority.decide("read_file", "src/main.rs", TargetKind::ExistingPath),
        ToolAuthorityDecision::Allow
    );
}

#[test]
fn availability_asks_about_the_tool_the_model_named_not_the_one_the_rules_are_read_under() {
    let holds_terminal = Authority::holding(&["terminal"]).ruled("bash", "*", PermissionAction::Allow);
    assert_eq!(
        holds_terminal.decide("terminal", "git status", TargetKind::CommandCwd),
        ToolAuthorityDecision::Allow
    );

    let holds_run_command = Authority::holding(&["run_command"]).ruled("bash", "*", PermissionAction::Allow);
    assert_eq!(
        holds_run_command.decide("terminal", "git status", TargetKind::CommandCwd),
        ToolAuthorityDecision::Unavailable
    );
}

#[test]
fn an_integration_the_child_holds_is_as_available_as_a_tool_it_holds() {
    let mut authority = Authority::holding(&[]);
    authority.integrations = vec![tool("mcp:test")];

    assert_eq!(
        authority.decide("mcp:test", "anything", TargetKind::None),
        ToolAuthorityDecision::Ask
    );
}

#[test]
fn a_session_grant_is_looked_up_under_the_name_the_call_is_judged_as() {
    let granted = Authority::holding(&["terminal"]).granted("run_command", "git status");

    assert_eq!(
        granted.decide("terminal", "git status", TargetKind::CommandCwd),
        ToolAuthorityDecision::Allow
    );
    assert_eq!(
        granted.decide("terminal", "git status", TargetKind::None),
        ToolAuthorityDecision::Ask
    );
}
