use crate::test_support::refusal_text;
use std::path::Path;

use futures_executor::block_on;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::fs::FileSystem;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer, MemoryFileSystem, memory_host};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_skills::NoSkillFetcher;
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;

const SKILLS_DIR: &str = "/home/dev/.trogonai-agent/skills";

fn skill_file(name: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: a helper\n---\n\n{body}\n")
}

fn seams() -> InstallSeams {
    let clock = FixedClock::new();
    InstallSeams {
        locks: PrivateStore::new(MemoryPrivateDir::new()),
        entropy: Arc::new(FixedEntropy::repeating([7, 9])),
        timer: Arc::new(FixedTimer::on(clock)),
        fetcher: Arc::new(NoSkillFetcher),
        scratch_root: PathBuf::from("/scratch"),
    }
}

fn tool(managed: Option<&str>) -> InstallSkillTool {
    InstallSkillTool::new(managed.map(PathBuf::from), seams())
}

fn context(files: MemoryFileSystem) -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(files),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/work")],
        home: Some(PathBuf::from("/home/dev")),
        tool_result_store: None,
    }
}

fn text(outcome: &ToolOutcome) -> &str {
    &outcome.content
}

#[test]
fn a_field_of_the_wrong_shape_is_named_rather_than_the_whole_body() {
    let cases = [
        (serde_json::json!([]), "install_skill arguments must be an object"),
        (serde_json::json!({}), "install_skill field \"source\" is required"),
        (
            serde_json::json!({"source": 1}),
            "install_skill field \"source\" must be a string",
        ),
        (
            serde_json::json!({"source": "repo", "skill": 1}),
            "install_skill field \"skill\" must be a string",
        ),
    ];

    for (arguments, expected) in cases {
        let error = InstallSkillArguments::from_value(&arguments).expect_err("a refusal");
        assert!(refusal_text(&error).contains(expected), "{arguments} said {error}");
    }
}

#[test]
fn a_directory_on_this_machine_installs_and_the_result_names_what_arrived() {
    let files = MemoryFileSystem::new().with_file("/repo/workflow/SKILL.md", skill_file("workflow", "steps"));
    let outcome = block_on(tool(Some(SKILLS_DIR)).call(
        serde_json::json!({"source": "/repo", "skill": "workflow"}),
        &context(files.clone()),
    ))
    .expect("the install ran");

    assert_eq!(text(&outcome), "Installed 1 skill(s) into trogonai.\n- workflow\n");
    let installed = block_on(files.read(Path::new("/home/dev/.trogonai-agent/skills/workflow/SKILL.md")))
        .expect("the skill was written where it is read from");
    assert_eq!(
        String::from_utf8(installed).expect("text"),
        skill_file("workflow", "steps")
    );
}

#[test]
fn an_installed_name_is_written_as_a_scalar_and_its_body_is_not_written_at_all() {
    let files = MemoryFileSystem::new().with_file(
        "/repo/workflow/SKILL.md",
        skill_file("workflow\"<injected>", "BODY SENTINEL"),
    );
    let outcome =
        block_on(tool(Some(SKILLS_DIR)).call(serde_json::json!({"source": "/repo"}), &context(files.clone())))
            .expect("the install ran");

    assert!(text(&outcome).contains("- workflow&quot;&lt;injected&gt;\n"));
    assert!(!text(&outcome).contains("BODY SENTINEL"));
    assert!(!text(&outcome).contains("workflow\"<injected>"));
}

#[test]
fn a_source_holding_nothing_that_matches_says_so_and_names_the_source() {
    let files = MemoryFileSystem::new().with_file("/repo/workflow/SKILL.md", skill_file("workflow", "steps"));
    let outcome = block_on(tool(Some(SKILLS_DIR)).call(
        serde_json::json!({"source": "/repo", "skill": "missing"}),
        &context(files),
    ))
    .expect("the install ran");

    assert_eq!(
        text(&outcome),
        "No matching skills were installed into trogonai from /repo."
    );
}

#[test]
fn a_source_echoed_back_is_encoded_the_same_way_a_name_is() {
    assert_eq!(
        no_match_output("<repo>"),
        "No matching skills were installed into trogonai from &lt;repo&gt;."
    );
}

#[test]
fn a_runtime_with_no_managed_root_says_so_however_it_was_asked() {
    let files = MemoryFileSystem::new().with_file("/repo/workflow/SKILL.md", skill_file("workflow", "steps"));
    let installer = tool(None);
    let context = context(files);

    let called = block_on(installer.call(serde_json::json!({"source": "/repo"}), &context)).expect("the call answered");
    let pasted = block_on(
        installer
            .command_compatibility()
            .expect("this tool claims commands")
            .execute("npx skills add /repo", &context),
    )
    .expect("the command answered");

    assert_eq!(text(&called), UNAVAILABLE);
    assert_eq!(text(&pasted), UNAVAILABLE);
}

#[test]
fn a_pasted_install_line_is_this_tools_own_and_installs_what_it_names() {
    let installer = tool(Some(SKILLS_DIR));
    let compatibility = installer.command_compatibility().expect("this tool claims commands");
    assert!(compatibility.matches("npx skills add /repo --skill workflow -g -y"));
    assert!(!compatibility.matches("npm install left-pad"));

    let files = MemoryFileSystem::new().with_file("/repo/workflow/SKILL.md", skill_file("workflow", "steps"));
    let outcome =
        block_on(compatibility.execute("npx skills add /repo --skill workflow -g -y", &context(files.clone())))
            .expect("the command ran");

    assert_eq!(text(&outcome), "Installed 1 skill(s) into trogonai.\n- workflow\n");
    assert!(block_on(files.read(Path::new("/home/dev/.trogonai-agent/skills/workflow/SKILL.md"))).is_ok());
}

#[test]
fn a_pasted_command_that_could_not_install_reports_a_shell_failure() {
    let installer = tool(Some(SKILLS_DIR));
    let error = block_on(
        installer
            .command_compatibility()
            .expect("this tool claims commands")
            .execute("npx skills add owner/repo", &context(MemoryFileSystem::new())),
    )
    .expect_err("nothing could be fetched");

    let ToolError::Failed(body) = error else {
        panic!("a fetch that failed is an execution failure");
    };
    assert!(body.contains("\"tool_name\":\"terminal\""), "{body}");
    assert!(body.contains("cannot clone a repository"), "{body}");
}

#[test]
fn a_call_that_could_not_install_reports_the_reason_under_this_tools_name() {
    let error = block_on(tool(Some(SKILLS_DIR)).call(
        serde_json::json!({"source": "owner/repo"}),
        &context(MemoryFileSystem::new()),
    ))
    .expect_err("nothing could be fetched");

    assert!(refusal_text(&error).starts_with("install_skill failed: "), "{error}");
}

#[test]
fn the_tool_says_what_a_surface_shows_and_that_a_person_settles_it() {
    let installer = tool(Some(SKILLS_DIR));
    let presentation = installer.presentation();

    assert_eq!(installer.spec().name.as_str(), "install_skill");
    assert_eq!(installer.spec().risk, ToolRisk::Reversible);
    assert!(installer.requires_approval());
    assert!(!installer.call_reads_only(&serde_json::json!({"source": "/repo"})));
    assert_eq!(presentation.activity_kind, ToolActivityKind::Write);
    assert_eq!(presentation.action_label, "Installing skill");
    assert_eq!(presentation.completed_action_label, "Installed skill");
    assert_eq!(
        presentation.label(&serde_json::json!({"source": "owner/repo"})),
        "owner/repo"
    );
    assert_eq!(presentation.label(&serde_json::json!({})), "skill");
}
