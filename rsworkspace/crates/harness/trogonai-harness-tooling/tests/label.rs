#![allow(clippy::expect_used)]

//! What one call is called, to somebody watching and to somebody asked.

use std::borrow::Cow;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;
use trogonai_harness_contracts::mutation::MutationInput;
use trogonai_harness_contracts::{
    CallPresentation, CommandCompatibility, FileMutationTool, LabelArgKind, PermissionTarget, Tool, ToolContext,
    ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_tooling::label::{
    ActionInput, MAX_RUN_COMMAND_ACTIVITY_BYTES, MAX_RUN_COMMAND_REFLOW_BYTES,
    format_historical_terminal_display_target, format_terminal_display_target, format_terminal_display_target_bounded,
    run_command_permission_label, web_fetch_progress_label, web_search_detail, web_search_progress_label,
};
use trogonai_harness_tooling::{Registry, is_provider_search_alias};
use trogonai_harness_types::{ToolActivityKind, ToolCall, ToolCallId, ToolName, WebFetchProgress, WebSearchProgress};

/// A tool that exists only to carry a presentation and, sometimes, a claim.
struct Described {
    spec: ToolSpec,
    presentation: CallPresentation,
    commands: bool,
    installs_skills: bool,
    searches: bool,
    declares_mutation: bool,
}

impl Described {
    fn new(name: &str, presentation: CallPresentation) -> Self {
        Self {
            spec: ToolSpec {
                name: ToolName::new(name).expect("a static tool name"),
                description: String::new(),
                input_schema: json!({}),
                risk: ToolRisk::ReadOnly,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
            presentation,
            commands: false,
            installs_skills: false,
            searches: false,
            declares_mutation: false,
        }
    }

    const fn running_commands(mut self) -> Self {
        self.commands = true;
        self
    }

    const fn claiming_skill_installs(mut self) -> Self {
        self.installs_skills = true;
        self
    }

    const fn composing_a_search_label(mut self) -> Self {
        self.searches = true;
        self
    }

    const fn declaring_file_mutation(mut self) -> Self {
        self.declares_mutation = true;
        self
    }
}

#[async_trait(?Send)]
impl Tool for Described {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }

    fn presentation(&self) -> CallPresentation {
        self.presentation.clone()
    }

    fn presentation_for(&self, arguments: &serde_json::Value) -> CallPresentation {
        if !self.searches {
            return self.presentation();
        }
        let mut presentation = self.presentation();
        presentation.label_arg_kind = LabelArgKind::None;
        presentation.label_arg_default = Cow::Owned(web_search_detail(arguments));
        presentation
    }

    fn uses_command_authority(&self, _arguments: &serde_json::Value) -> bool {
        self.commands
    }

    fn command_compatibility(&self) -> Option<&dyn CommandCompatibility> {
        self.installs_skills.then_some(self as &dyn CommandCompatibility)
    }

    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        self.declares_mutation.then_some(self as &dyn FileMutationTool)
    }
}

impl FileMutationTool for Described {
    fn mutation_input(&self, arguments: &serde_json::Value) -> Result<MutationInput, ToolError> {
        Ok(MutationInput::Write {
            path: arguments
                .get("path")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            content: String::new(),
        })
    }
}

#[async_trait]
impl CommandCompatibility for Described {
    fn matches(&self, command: &str) -> bool {
        command.starts_with("npx skills add ")
    }

    async fn execute(&self, _command: &str, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text("installed"))
    }
}

fn presentation(
    kind: ToolActivityKind,
    running: &'static str,
    arg: LabelArgKind,
    default: &'static str,
) -> CallPresentation {
    CallPresentation::new(kind)
        .labelled(running, "Done")
        .naming(arg, default)
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    for tool in [
        Described::new(
            "read_file",
            presentation(ToolActivityKind::Read, "Reading", LabelArgKind::Path, "file"),
        ),
        Described::new(
            "write_file",
            presentation(ToolActivityKind::Write, "Writing", LabelArgKind::Path, "file"),
        )
        .declaring_file_mutation(),
        Described::new(
            "edit_file",
            presentation(ToolActivityKind::Write, "Editing", LabelArgKind::Path, "file"),
        )
        .declaring_file_mutation(),
        Described::new(
            "copy_file",
            presentation(ToolActivityKind::Write, "Copying", LabelArgKind::Source, "file"),
        ),
        Described::new(
            "rename_file",
            presentation(ToolActivityKind::Write, "Renaming", LabelArgKind::OldPath, "file"),
        ),
        Described::new(
            "memory",
            presentation(ToolActivityKind::Write, "Remembering", LabelArgKind::Action, "memory"),
        ),
        Described::new(
            "skill",
            presentation(ToolActivityKind::Read, "Loading skill", LabelArgKind::Name, "skill"),
        ),
        Described::new(
            "ask_user_question",
            presentation(ToolActivityKind::Read, "Asking", LabelArgKind::Query, ""),
        ),
        Described::new(
            "web_search",
            presentation(ToolActivityKind::Read, "Searching", LabelArgKind::Query, "web"),
        )
        .composing_a_search_label(),
        Described::new(
            "run_command",
            presentation(ToolActivityKind::Command, "Running", LabelArgKind::Command, "command"),
        )
        .running_commands(),
        Described::new(
            "install_skill",
            presentation(
                ToolActivityKind::Write,
                "Installing skill",
                LabelArgKind::Source,
                "skill",
            ),
        )
        .claiming_skill_installs(),
    ] {
        registry
            .register(Arc::new(tool) as Arc<dyn Tool>)
            .expect("distinct names");
    }
    registry
}

fn call(name: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("call").expect("a static call id"),
        ToolName::new(name).expect("a static tool name"),
        arguments_json.to_owned(),
    )
}

fn plain(registry: &Registry, call: &ToolCall) -> String {
    ActionInput::new(registry, call)
        .plain_label()
        .expect("one tool claims the command")
}

fn permission(registry: &Registry, call: &ToolCall) -> String {
    registry.permission_label(call).expect("one tool claims the command")
}

#[test]
fn an_mcp_tool_this_session_can_reach_reads_as_one() {
    let registry = registry();
    let call = call("mcp_lookup", "{}");

    assert_eq!(
        ActionInput::new(&registry, &call)
            .as_available_mcp_tool()
            .plain_label()
            .expect("nothing claims it"),
        "MCP: mcp_lookup"
    );
    assert_eq!(plain(&registry, &call), "Working: mcp_lookup");
}

#[test]
fn a_label_comes_from_the_registry_it_was_given() {
    let mut registry = Registry::new();
    registry
        .register(Arc::new(Described::new(
            "custom_presentation",
            presentation(
                ToolActivityKind::Read,
                "Inspecting",
                LabelArgKind::Name,
                "custom fallback",
            ),
        )) as Arc<dyn Tool>)
        .expect("the only name");

    let named = call("custom_presentation", r#"{"name":"registry metadata"}"#);
    assert_eq!(plain(&registry, &named), "Inspecting registry metadata");

    let unnamed = call("custom_presentation", "{}");
    assert_eq!(plain(&registry, &unnamed), "Inspecting custom fallback");
}

#[test]
fn web_progress_reads_as_a_sentence_in_every_variant() {
    assert_eq!(
        web_search_progress_label(&WebSearchProgress::QueryStarted("current Zig release".to_owned())),
        "Searching current Zig release"
    );
    assert_eq!(
        web_search_progress_label(&WebSearchProgress::ResultsReceived {
            query: "current Zig release".to_owned(),
            result_count: 1,
        }),
        "Found 1 result for current Zig release"
    );
    assert_eq!(
        web_search_progress_label(&WebSearchProgress::ResultsReceived {
            query: "current Zig release".to_owned(),
            result_count: 4,
        }),
        "Found 4 results for current Zig release"
    );
    assert_eq!(
        web_fetch_progress_label(&WebFetchProgress::Fetching("https://ziglang.org".to_owned())),
        "Fetching https://ziglang.org"
    );
    assert_eq!(
        web_fetch_progress_label(&WebFetchProgress::Converting("https://ziglang.org".to_owned())),
        "Converting https://ziglang.org"
    );
}

#[test]
fn a_command_a_tool_claims_reads_under_that_tools_name() {
    let registry = registry();
    let call = call(
        "run_command",
        r#"{"command":"npx skills add vercel-labs/agent-skills -g -y"}"#,
    );

    let activity = registry
        .run_command_activity("", &call)
        .expect("one tool claims the command")
        .expect("the call runs a command");
    assert_eq!(
        activity
            .compatibility_tool
            .expect("the install tool claims it")
            .spec()
            .name
            .as_str(),
        "install_skill"
    );

    assert_eq!(
        plain(&registry, &call),
        "Installing skill npx skills add vercel-labs/agent-skills -g -y"
    );
    assert_eq!(
        permission(&registry, &call),
        "install_skill npx skills add vercel-labs/agent-skills -g -y"
    );
}

#[test]
fn a_command_across_several_lines_reads_as_one() {
    let registry = registry();
    for (arguments_json, expected) in [
        (
            r#"{"command":"cat <<'EOF'\nline one\nEOF"}"#,
            "cat <<'EOF' line one EOF",
        ),
        (
            r#"{"command":"\r\n\tprintf first\r\n    printf  second\r\t\n"}"#,
            "printf first printf  second",
        ),
        (r#"{"command":"printf  'literal \\x0a'"}"#, r"printf  'literal \x0a'"),
        (r#"{"command":"printf \u0007"}"#, r"printf \x07"),
    ] {
        let call = call("run_command", arguments_json);
        let activity = registry
            .run_command_activity("", &call)
            .expect("nothing claims these")
            .expect("the call runs a command");
        assert_eq!(activity.detail, expected, "for {arguments_json}");
    }
}

#[test]
fn only_the_workspace_root_itself_abbreviates_away() {
    let registry = registry();
    for (arguments_json, expected) in [
        (
            r#"{"command":"cd /home/example/workspace/packages/cli && pwd"}"#,
            "cd ./packages/cli && pwd",
        ),
        (r#"{"command":"printf '/home/example/workspace'"}"#, "printf '.'"),
        (
            r#"{"command":"printf \"/home/example/workspace/src/main.zig\""}"#,
            "printf \"./src/main.zig\"",
        ),
        (
            r#"{"command":"printf /home/example/workspace /home/example/workspace/src"}"#,
            "printf . ./src",
        ),
        (
            r#"{"command":"cd /home/example/workspace-other && pwd"}"#,
            "cd /home/example/workspace-other && pwd",
        ),
        (
            r#"{"command":"cd /home/example/other && pwd"}"#,
            "cd /home/example/other && pwd",
        ),
        (
            r#"{"command":"cd /prefix/home/example/workspace && pwd"}"#,
            "cd /prefix/home/example/workspace && pwd",
        ),
    ] {
        let call = call("run_command", arguments_json);
        let activity = registry
            .run_command_activity("/home/example/workspace/", &call)
            .expect("nothing claims these")
            .expect("the call runs a command");
        assert_eq!(activity.detail, expected, "for {arguments_json}");
    }
}

#[test]
fn the_question_about_a_command_shows_it_unabbreviated() {
    let registry = registry();
    let call = call(
        "run_command",
        r#"{"command":"cd /home/example/workspace/packages/cli && pwd"}"#,
    );
    assert_eq!(
        permission(&registry, &call),
        "shell.run cd /home/example/workspace/packages/cli && pwd"
    );
}

#[test]
fn a_search_says_what_it_was_fenced_to() {
    let registry = registry();
    let call = call(
        "web_search",
        r#"{"query":"current Zig release","blocked_domains":["spam.example","ads.example"]}"#,
    );
    assert_eq!(
        plain(&registry, &call),
        "Searching current Zig release | blocked: spam.example, ads.example"
    );

    assert_eq!(
        web_search_detail(&json!({
            "query": "current Zig release",
            "allowed_domains": ["a.example", "b.example", "c.example", "d.example", 7],
        })),
        "current Zig release | allowed: a.example, b.example, c.example +2"
    );
    assert_eq!(web_search_detail(&json!({ "allowed_domains": [] })), "web");
    assert_eq!(
        web_search_detail(&json!({ "blocked_domains": [7] })),
        "web | blocked: ?"
    );
}

#[test]
fn a_command_too_long_to_show_is_cut_and_stays_text() {
    let registry = registry();
    let command = "\u{e9}\r\n".repeat(20_000);
    let call = call(
        "run_command",
        &serde_json::to_string(&json!({ "command": command })).expect("a serialisable command"),
    );

    let label = plain(&registry, &call);
    assert!(label.len() <= 128, "{label}");
    assert!(!label.contains(['\r', '\n']));
    assert!(!label.contains("\\x0a"));
    assert!(!label.contains("\\x0d"));
    assert!(label.ends_with("..."));
}

#[test]
fn a_command_worth_warning_about_carries_the_warning_into_the_question() {
    let registry = registry();
    let plain_command = call("run_command", r#"{"command":"npm test","cwd":"/tmp/trogonai"}"#);
    assert_eq!(permission(&registry, &plain_command), "shell.run npm test");

    let risky = call("run_command", r#"{"command":"git reset --hard"}"#);
    let label = permission(&registry, &risky);
    assert!(
        label.contains("risk: command may discard version-control state"),
        "{label}"
    );
    assert!(label.contains("safer: inspect git status first"), "{label}");

    assert_eq!(
        run_command_permission_label("rm -rf build"),
        "shell.run rm -rf build (risk: command may remove files forcefully; \
         safer: inspect targets first)"
    );
}

#[test]
fn every_shape_of_call_still_reads_as_a_sentence() {
    let registry = registry();
    for (name, arguments_json, expected) in [
        ("read_file", r#"{"path":"src/main.zig"}"#, "Reading src/main.zig"),
        ("run_command", r#"{"command":"zig build"}"#, "Running zig build"),
        ("ask_user_question", "{}", "Asking "),
        ("memory", r#"{"action":"save"}"#, "Remembering save"),
        ("skill", r#"{"name":"workflow"}"#, "Loading skill workflow"),
        (
            "install_skill",
            r#"{"source":"vercel-labs/agent-skills","skill":"workflow"}"#,
            "Installing skill vercel-labs/agent-skills",
        ),
        (
            "copy_file",
            r#"{"source":"src/a.zig","destination":"src/b.zig"}"#,
            "Copying src/a.zig -> src/b.zig",
        ),
        (
            "rename_file",
            r#"{"old_path":"src/a.zig","new_path":"src/b.zig"}"#,
            "Renaming src/a.zig -> src/b.zig",
        ),
        ("unknown_tool", "{}", "Working: unknown_tool"),
        ("read_file", "{", "Working: read_file"),
        ("write_file", r#"{"path":"src/a.zig"}"#, "Writing file"),
    ] {
        let call = call(name, arguments_json);
        assert_eq!(plain(&registry, &call), expected, "for {name}");
    }
}

#[test]
fn a_prepared_skill_name_replaces_the_argument_label() {
    let registry = registry();
    let call = call("skill", r#"{"location":"/skills/demo/SKILL.md"}"#);

    let label = ActionInput::new(&registry, &call)
        .with_resolved_skill_name("demo")
        .plain_label()
        .expect("a prepared skill names the call");

    assert_eq!(label, "Loading skill demo");
}

#[test]
fn a_change_to_a_file_can_be_shown_at_the_path_a_surface_prefers() {
    let registry = registry();
    let call = call("edit_file", r#"{"path":"src/a.zig"}"#);
    assert_eq!(
        ActionInput::new(&registry, &call)
            .showing_file("src/relative.zig")
            .plain_label()
            .expect("nothing claims it"),
        "Editing src/relative.zig"
    );
}

#[test]
fn a_search_the_provider_ran_is_still_named() {
    let registry = registry();
    assert!(is_provider_search_alias("perplexity_search"));
    assert!(is_provider_search_alias("parallel_search"));
    assert!(!is_provider_search_alias("web_search"));

    let empty = call("perplexity_search", "{}");
    assert_eq!(plain(&registry, &empty), "Searching web");

    let queried = call("parallel_search", r#"{"query":"current Zig release"}"#);
    assert_eq!(plain(&registry, &queried), "Searching current Zig release");

    let malformed = call("perplexity_search", "{");
    assert_eq!(plain(&registry, &malformed), "Searching web");
}

#[test]
fn a_call_whose_arguments_say_nothing_is_named_by_its_tool_alone() {
    let registry = registry();
    assert_eq!(permission(&registry, &call("memory", "{")), "memory");
    assert_eq!(permission(&registry, &call("memory", "{}")), "memory");
    assert_eq!(permission(&registry, &call("unknown_tool", "{}")), "unknown_tool");
    assert_eq!(permission(&registry, &call("run_command", "{}")), "run_command");
    assert_eq!(
        permission(&registry, &call("write_file", r#"{"path":"src/a.zig"}"#)),
        "write_file file"
    );
    assert_eq!(
        permission(
            &registry,
            &call("copy_file", r#"{"source":"a.zig","destination":"b.zig"}"#)
        ),
        "copy_file a.zig -> b.zig"
    );
    assert_eq!(
        permission(&registry, &call("skill", r#"{"name":"workflow"}"#)),
        "skill workflow"
    );
}

#[test]
fn a_name_is_dynamic_only_when_nothing_registered_owns_it() {
    let registry = registry();
    let advertised = [
        ToolName::new("mcp_lookup").expect("a static tool name"),
        ToolName::new("read_file").expect("a static tool name"),
    ];

    assert!(registry.names_dynamic_mcp_tool(&advertised[0], &advertised));
    assert!(!registry.names_dynamic_mcp_tool(&advertised[1], &advertised));
    assert!(!registry.names_dynamic_mcp_tool(&ToolName::new("absent").expect("a static tool name"), &advertised));
}

#[test]
fn a_call_that_runs_nothing_has_no_command_activity() {
    let registry = registry();
    assert!(
        registry
            .run_command_activity("", &call("read_file", r#"{"path":"a.zig"}"#))
            .expect("nothing claims it")
            .is_none()
    );
    assert!(
        registry
            .run_command_activity("", &call("run_command", "{"))
            .expect("nothing claims it")
            .is_none()
    );
    assert!(
        registry
            .run_command_activity("", &call("run_command", "{}"))
            .expect("nothing claims it")
            .is_none()
    );
}

#[test]
fn terminal_display_target_bounds_and_sanitizes_command_metadata() {
    let raw = format!("/tmp/workspace/build\n\x1b[31m{}", "é".repeat(120));
    let target = format_terminal_display_target("/tmp/workspace", &raw);
    assert!(target.starts_with("./build "));
    assert!(target.len() <= MAX_RUN_COMMAND_ACTIVITY_BYTES);
    assert!(!target.contains('\x1b'));
    assert!(!target.contains('\n'));
    assert!(std::str::from_utf8(target.as_bytes()).is_ok());
    assert!(target.ends_with("..."));
}

#[test]
fn historical_terminal_target_uses_the_live_projection_budget() {
    let command = format!("/tmp/workspace/build\n{}", "é".repeat(120));
    let target = format_historical_terminal_display_target(&command, "/tmp/workspace").expect("target");

    assert!(target.starts_with("./build "));
    assert!(target.len() <= MAX_RUN_COMMAND_ACTIVITY_BYTES);
    assert!(target.ends_with("..."));
}

#[test]
fn historical_terminal_target_without_a_root_refuses_absolute_paths() {
    assert_eq!(format_historical_terminal_display_target("cat /tmp/result", ""), None);
    assert_eq!(
        format_historical_terminal_display_target("printf ready", ""),
        Some("printf ready".to_owned())
    );
}

#[test]
fn terminal_display_target_bounded_keeps_the_launch_command_up_to_the_caller_bound() {
    let command = format!("bun run {}", "pipeline-stage-".repeat(30));
    let compact = format_terminal_display_target("", &command);
    assert!(compact.len() <= MAX_RUN_COMMAND_ACTIVITY_BYTES);
    assert!(compact.ends_with("..."));

    let reflow = format_terminal_display_target_bounded("", &command, MAX_RUN_COMMAND_REFLOW_BYTES);
    assert_eq!(reflow, command);
}
