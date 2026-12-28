use std::sync::Arc;

use trogonai_harness_contracts::schema::capped_description;
use trogonai_harness_contracts::{FileChangeKind, ScriptCommand, ScriptCommands};

use super::*;

/// A tool that says about itself exactly what a test needs it to.
struct Described {
    spec: ToolSpec,
    opted_in: bool,
    advertised: bool,
    changes: Option<FileChangeKind>,
    runs_commands: bool,
}

impl Described {
    fn reading(name: &str) -> Self {
        Self {
            spec: ToolSpec {
                name: ToolName::new(name).expect("a tool name"),
                description: String::new(),
                input_schema: serde_json::json!({ "type": "object" }),
                risk: ToolRisk::ReadOnly,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
            opted_in: true,
            advertised: true,
            changes: None,
            runs_commands: false,
        }
    }

    fn commanding(name: &str) -> Self {
        let mut tool = Self::reading(name);
        tool.spec.risk = ToolRisk::Reversible;
        tool.runs_commands = true;
        tool
    }

    fn editing(name: &str) -> Self {
        let mut tool = Self::reading(name);
        tool.spec.risk = ToolRisk::Reversible;
        tool.changes = Some(FileChangeKind::Edit);
        tool
    }

    /// The tool a session offers as `name`, which edits or runs commands when
    /// its name says so.
    fn named(name: &str) -> Self {
        if EDIT_TOOLS.contains(&name) {
            Self::editing(name)
        } else if COMMAND_TOOLS.contains(&name) {
            Self::commanding(name)
        } else {
            Self::reading(name)
        }
    }
}

#[async_trait(?Send)]
impl Tool for Described {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn script_callable(&self) -> bool {
        self.opted_in
    }

    fn is_advertised(&self) -> bool {
        self.advertised
    }

    fn declared_file_change(&self) -> Option<FileChangeKind> {
        self.changes
    }

    fn script_commands(&self) -> Option<&dyn ScriptCommands> {
        self.runs_commands.then_some(self)
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }
}

impl ScriptCommands for Described {
    fn script_command(&self, _arguments: &serde_json::Value) -> Result<ScriptCommand, String> {
        ScriptCommand::new("true", None)
    }

    fn running_to_the_end(&self) -> Arc<dyn Tool> {
        Arc::new(Self::commanding(self.spec.name.as_str()))
    }
}

fn registry(tools: impl IntoIterator<Item = Described>) -> Registry {
    tools
        .into_iter()
        .try_fold(Registry::new(), |registry, tool| registry.with(Arc::new(tool)))
        .expect("distinct names")
}

fn reach(names: &[&str], mcp: bool) -> ScriptReach {
    ScriptReach::of(
        &registry(names.iter().map(|name| Described::named(name))),
        |_| true,
        mcp,
    )
}

const FILE_TOOLS: [&str; 5] = ["file_info", "glob_files", "grep_files", "list_files", "read_file"];

const EDIT_TOOLS: [&str; 6] = [
    "write_file",
    "edit_file",
    "create_folder",
    "delete_file",
    "rename_file",
    "copy_file",
];

const COMMAND_TOOLS: [&str; 2] = ["shell", "bash"];

/// One session per combination of what a program can reach, with its tool.
fn every_form() -> Vec<(ScriptReach, RunScriptTool)> {
    let mut forms = Vec::new();
    let many: Vec<String> = (0..80).map(|index| format!("workspace_reader_{index}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let edits = [&FILE_TOOLS[..], &EDIT_TOOLS[..]].concat();
    let many_edits = [&many[..], &EDIT_TOOLS[..]].concat();
    for commands in [None, Some("shell"), Some("bash")] {
        for files in [&[][..], &FILE_TOOLS[..], &edits[..], &many_edits[..], &many[..]] {
            for lsp in [false, true] {
                for mcp in [false, true] {
                    let mut names = files.to_vec();
                    names.extend(lsp.then_some("lsp"));
                    names.extend(commands);
                    let reach = reach(&names, mcp);
                    if let Some(tool) = RunScriptTool::reaching(&reach) {
                        forms.push((reach, tool));
                    }
                }
            }
        }
    }
    assert_eq!(forms.len(), 59, "every combination but the empty one is offered");
    forms
}

fn code_description(tool: &RunScriptTool) -> &str {
    tool.spec.input_schema["properties"]["code"]["description"]
        .as_str()
        .expect("the code argument is described")
}

#[test]
fn every_description_reaches_a_provider_whole() {
    for (reach, tool) in every_form() {
        for text in [tool.spec.description.as_str(), code_description(&tool)] {
            assert!(
                text.len() <= DESCRIPTION_MAX_BYTES,
                "{} bytes is more than a provider is sent for {reach:?}",
                text.len()
            );
            assert_eq!(capped_description(text), text);
        }
        let description = &tool.spec.description;
        assert!(description.contains("A call that needs approval is asked about"));
        assert!(description.contains("the code argument lists"));
        assert!(description.contains("There is no require, fetch, process, filesystem or timer."));
        assert!(code_description(&tool).ends_with("`console.log` lines are shown after the result."));
    }
}

#[test]
fn a_description_names_only_the_objects_its_session_has() {
    for (reach, tool) in every_form() {
        let said = format!("{} {}", tool.spec.description, code_description(&tool));
        for (present, teaches) in [
            (reach.mcp, "mcp."),
            (reach.mcp, "MCP"),
            (reach.language_services, "lsp."),
            (!reach.tools.is_empty(), "tools.<name>"),
        ] {
            assert_eq!(said.contains(teaches), present, "{teaches} for {reach:?}: {said}");
        }
    }
}

#[test]
fn a_model_is_told_a_script_can_change_files_only_where_one_can() {
    for (reach, tool) in every_form() {
        let edits = reach.tools.iter().any(|name| EDIT_TOOLS.contains(&name.as_str()));
        let said = &tool.spec.description;
        assert_eq!(
            said.contains("Some change files; each change is approved as a direct one is"),
            edits,
            "{reach:?}: {said}"
        );
        assert_eq!(
            said.contains("Read-only built-ins"),
            !edits && !reach.tools.is_empty() && reach.commands.is_none(),
            "{reach:?}: {said}"
        );
    }
    // The rules that keep the edit tools from the model keep them from its scripts.
    let offered = registry([Described::reading("read_file"), Described::editing("edit_file")]);
    let reach = ScriptReach::of(&offered, |spec| spec.risk == ToolRisk::ReadOnly, false);
    let tool = RunScriptTool::reaching(&reach).expect("a reader");
    assert!(
        !tool.spec.description.contains("change files"),
        "{}",
        tool.spec.description
    );
    assert!(!code_description(&tool).contains("edit_file"));
}

#[test]
fn a_model_is_told_how_to_run_a_command_only_where_a_script_can() {
    for (reach, tool) in every_form() {
        let commands = reach
            .tools
            .iter()
            .map(ToolName::as_str)
            .find(|name| COMMAND_TOOLS.contains(name));
        let code = code_description(&tool);
        assert_eq!(
            tool.spec.description.contains("One runs shell commands"),
            commands.is_some(),
            "{reach:?}"
        );
        assert_eq!(
            code.contains("exitCode, output, truncated"),
            commands.is_some(),
            "{reach:?}"
        );
        if let Some(name) = commands {
            assert!(
                code.contains(&format!("`await tools.{name}({{ command }})` waits")),
                "{code}"
            );
            assert!(code.contains("one at a time, in the order asked"), "{code}");
        }
    }
}

#[test]
fn a_session_with_only_mcp_is_told_built_ins_cannot_be_called() {
    let refuses = "Only MCP tools can be called, not built-in tools";
    assert!(RunScriptTool::for_mcp().spec.description.contains(refuses));
    let with_lsp = RunScriptTool::reaching(&reach(&["lsp"], true)).expect("something to call");
    assert!(!with_lsp.spec.description.contains(refuses));
    assert!(with_lsp.spec.description.contains("await lsp.references("));
}

#[test]
fn the_built_ins_are_named_where_the_program_is_written() {
    for (names, mcp) in [(&["read_file", "lsp"][..], false), (&["read_file", "lsp"][..], true)] {
        let tool = RunScriptTool::reaching(&reach(names, mcp)).expect("something to call");
        assert!(
            code_description(&tool).contains("directly: read_file."),
            "lsp is not one of tools.*"
        );
    }
    let every = RunScriptTool::reaching(&reach(&[&FILE_TOOLS[..], &["lsp"]].concat(), true)).expect("reach");
    assert!(
        code_description(&every).contains("directly: file_info, glob_files, grep_files, list_files, read_file."),
        "{}",
        code_description(&every)
    );
}

#[test]
fn names_that_do_not_fit_are_left_out_whole() {
    let (reach, tool) = every_form().pop().expect("the largest form");
    assert_eq!(reach.tools.len(), 81);
    assert!(!code_description(&tool).contains("workspace_reader_"));
    assert!(code_description(&tool).contains("a wrong name throws with the ones there are"));
}

#[test]
fn the_lookups_and_every_lsp_call_are_listed_where_the_program_is_written() {
    let shorter = RunScriptTool::reaching(&reach(&["lsp", "shell"], true)).expect("something to call");
    let tool = RunScriptTool::reaching(&reach(&["lsp"], true)).expect("something to call");
    for call in [
        "mcp.servers()",
        "mcp.search(",
        "mcp.describe(name)",
        "lsp.references(path, line, symbol, { occurrence })",
        "lsp.definition(",
        "lsp.hover(",
        "lsp.diagnostics(path)",
        "lsp.documentSymbols(path)",
        "lsp.workspaceSymbols(query)",
    ] {
        assert!(code_description(&tool).contains(call), "missing {call}");
        assert!(
            code_description(&shorter).contains(call),
            "missing {call} beside a shell"
        );
    }
}

#[test]
fn a_tool_is_reached_only_when_it_opted_in_its_effects_can_be_told_and_it_is_offered() {
    let mut kept_out = Described::reading("not_opted_in");
    kept_out.opted_in = false;
    let mut changes = Described::reading("changes_things");
    changes.spec.risk = ToolRisk::Reversible;
    let mut hidden = Described::reading("hidden");
    hidden.advertised = false;
    let registry = registry([
        kept_out,
        changes,
        hidden,
        Described::reading("denied_by_a_rule"),
        Described::reading("read_file"),
        Described::editing("edit_file"),
        Described::commanding("shell"),
    ]);

    let reach = ScriptReach::of(&registry, |spec| spec.name.as_str() != "denied_by_a_rule", false);

    let names: Vec<&str> = reach.tools.iter().map(ToolName::as_str).collect();
    assert_eq!(names, ["edit_file", "read_file", "shell"]);
}

#[test]
fn a_session_with_nothing_to_call_is_offered_no_script_tool() {
    assert!(RunScriptTool::reaching(&ScriptReach::default()).is_none());
    assert!(RunScriptTool::reaching(&reach(&["read_file"], false)).is_some());
}

#[test]
fn a_program_must_be_a_non_blank_string() {
    assert!(program(&serde_json::json!({})).is_err());
    assert!(program(&serde_json::json!({ "code": 3 })).is_err());
    assert!(program(&serde_json::json!({ "code": "  \n" })).is_err());
    assert_eq!(program(&serde_json::json!({ "code": "return 1" })), Ok("return 1"));
}

#[test]
fn a_program_over_the_size_limit_is_refused_with_both_sizes() {
    let code = "x".repeat(MAX_PROGRAM_BYTES + 1);
    let refusal = program(&serde_json::json!({ "code": code })).expect_err("too large");
    assert!(refusal.contains(&(MAX_PROGRAM_BYTES + 1).to_string()));
    assert!(refusal.contains(&MAX_PROGRAM_BYTES.to_string()));
}
