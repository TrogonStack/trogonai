use crate::test_support::refusal_text;
use trogonai_harness_skills::SkillName;

use futures_executor::block_on;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_skills::{RootSpec, SkillSource};
use trogonai_harness_types::{SessionId, ToolCallId};

use super::*;

const WORKSPACE: [RootSpec<'static>; 1] = [RootSpec::new(SkillSource::WorkspaceShared, ".trogonai-agent/skills")];

fn policy() -> RootPolicy<'static> {
    RootPolicy {
        workspace_roots: &WORKSPACE,
        managed_root_source: None,
        global_roots: &[],
    }
}

fn skill_file(name: &str, description: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\n\nBody of {name}.\n")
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

fn call(files: MemoryFileSystem, arguments: serde_json::Value) -> Result<ToolOutcome, ToolError> {
    let tool = SkillTool::new("/home/dev/.trogonai-agent/skills", policy());
    block_on(tool.call(arguments, &context(files)))
}

fn notices(outcome: &ToolOutcome) -> Vec<String> {
    outcome
        .observations
        .as_ref()
        .map(|reports| reports.context_notices.clone())
        .unwrap_or_default()
}

#[test]
fn arguments_that_are_not_an_object_are_refused_by_their_shape() {
    let error = SkillArguments::from_value(&serde_json::json!([])).expect_err("a refusal");

    assert!(refusal_text(&error).contains("must be an object"));
}

#[test]
fn a_call_with_no_name_and_no_location_is_told_a_location_is_required() {
    let error = SkillArguments::from_value(&serde_json::json!({})).expect_err("a refusal");

    assert!(refusal_text(&error).contains("skill requires an advertised location"));
}

#[test]
fn offset_without_a_name_requires_the_legacy_named_resource_form() {
    let error = SkillArguments::from_value(&serde_json::json!({"location":"/installed/workflow","offset":128}))
        .expect_err("a refusal");

    assert!(refusal_text(&error).contains("legacy named resource form"));
}

#[test]
fn a_call_may_name_only_an_advertised_location() {
    let arguments = SkillArguments::from_value(&serde_json::json!({"location":"/installed/workflow"}))
        .expect("well-formed arguments");

    assert_eq!(arguments.location, Some(PathBuf::from("/installed/workflow")));
    assert!(arguments.name.is_none());
}

#[test]
fn a_field_of_the_wrong_type_is_named_rather_than_the_whole_body() {
    let cases = [
        (serde_json::json!({"name": 1}), "\"name\" must be a string"),
        (
            serde_json::json!({"name": "a", "location": 1}),
            "\"location\" must be a string",
        ),
        (
            serde_json::json!({"name": "a", "resource": []}),
            "\"resource\" must be a string",
        ),
        (
            serde_json::json!({"name": "a", "offset": -1}),
            "\"offset\" must be a non-negative integer",
        ),
        (
            serde_json::json!({"name": "a", "offset": 1.5}),
            "\"offset\" must be a non-negative integer",
        ),
    ];

    for (arguments, expected) in cases {
        let error = SkillArguments::from_value(&arguments).expect_err("a refusal");
        assert!(refusal_text(&error).contains(expected), "{arguments} said {error}");
    }
}

#[test]
fn every_field_a_caller_gave_reaches_the_load_as_it_was_written() {
    let arguments = SkillArguments::from_value(&serde_json::json!({
        "name": "deploy",
        "location": "/work/.trogonai-agent/skills/deploy",
        "resource": "docs/runbook.md",
        "offset": 128
    }))
    .expect("well-formed arguments");

    assert_eq!(
        arguments,
        SkillArguments {
            name: Some("deploy".to_owned()),
            location: Some(PathBuf::from("/work/.trogonai-agent/skills/deploy")),
            resource: Some("docs/runbook.md".to_owned()),
            offset: 128,
        }
    );
}

#[test]
fn skill_presentation_distinguishes_the_initial_document_from_resource_reads() {
    let cases = [
        (serde_json::json!({"name":"workflow"}), None),
        (
            serde_json::json!({"location":"/installed/workflow","resource":""}),
            None,
        ),
        (
            serde_json::json!({"name":"workflow","resource":"SKILL.md","offset":0}),
            None,
        ),
        (
            serde_json::json!({"name":"workflow","resource":"references/contract-design.md"}),
            Some((
                "Reading skill resource",
                "Read skill resource",
                "references/contract-design.md",
            )),
        ),
        (
            serde_json::json!({"name":"workflow","offset":128}),
            Some(("Reading skill resource", "Read skill resource", "SKILL.md")),
        ),
        (
            serde_json::json!({"name":"workflow","resource":"","offset":128}),
            Some(("Reading skill resource", "Read skill resource", "SKILL.md")),
        ),
    ];

    for (arguments, expected) in cases {
        let resolved = skill_presentation(&arguments);
        match expected {
            None => assert!(resolved.is_none(), "{arguments}"),
            Some((active, completed, label)) => {
                let presentation = resolved.expect("presentation");
                assert_eq!(presentation.action_label, active);
                assert_eq!(presentation.completed_action_label, completed);
                assert_eq!(presentation.label(&arguments), label);
            }
        }
    }
}

#[test]
fn a_skill_the_catalog_lists_comes_back_as_its_own_file() {
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/deploy/SKILL.md",
        skill_file("deploy", "Ship it"),
    );

    let outcome = call(files, serde_json::json!({"name": "deploy"})).expect("a load");

    assert!(outcome.content.contains("<skill_content name=\"deploy\""));
    assert!(outcome.content.contains("Body of deploy."));
    assert!(notices(&outcome).is_empty());
}

#[test]
fn a_skill_that_loaded_is_named_for_telemetry_by_its_catalog_name() {
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/deploy/SKILL.md",
        skill_file("deploy", "Ship it"),
    );

    let outcome = call(files, serde_json::json!({"name": "deploy"})).expect("a load");

    let observations = outcome.observations.expect("a load reports what it loaded");
    assert_eq!(observations.skill, Some(SkillUse::loaded("deploy")));
}

#[test]
fn a_read_of_its_own_file_by_name_is_a_load_of_the_skill() {
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/deploy/SKILL.md",
        skill_file("deploy", "Ship it"),
    );

    let outcome = call(files, serde_json::json!({"name": "deploy", "resource": "SKILL.md"})).expect("a load");

    let observations = outcome.observations.expect("a load reports what it loaded");
    assert_eq!(observations.skill, Some(SkillUse::loaded("deploy")));
}

#[test]
fn a_read_of_a_skill_resource_names_the_skill_and_the_resource() {
    let files = MemoryFileSystem::new()
        .with_file(
            "/work/.trogonai-agent/skills/deploy/SKILL.md",
            skill_file("deploy", "Ship it"),
        )
        .with_file("/work/.trogonai-agent/skills/deploy/docs/runbook.md", "Step one.\n");

    let outcome = call(
        files,
        serde_json::json!({"name": "deploy", "resource": "docs/runbook.md"}),
    )
    .expect("a read");

    let observations = outcome.observations.expect("a read reports what it read");
    assert_eq!(
        observations.skill,
        Some(SkillUse::reading("deploy", "docs/runbook.md")),
        "the resource is the conventions' skill-relative name, not where it was read from",
    );
}

#[test]
fn a_skill_nobody_advertises_names_no_skill() {
    let error = call(MemoryFileSystem::new(), serde_json::json!({"name": "deploy"})).expect_err("a refusal");

    let ToolError::Reported { observations, .. } = error else {
        unreachable!("an unknown skill is a refusal the model reads");
    };
    assert_eq!(observations.skill, None);
}

#[test]
fn a_linked_skill_opens_once_the_run_shares_a_directory_that_admits_it() {
    let files = MemoryFileSystem::new()
        .with_file("/external-store/deploy/SKILL.md", skill_file("deploy", "Ship it"))
        .with_link("/work/.trogonai-agent/skills/deploy", "/external-store/deploy");
    let shared = SharedSymlinkAuthorities::default();
    let tool = SkillTool::new("/home/dev/.trogonai-agent/skills", policy()).with_symlink_authorities(shared.clone());
    let context = context(files);

    let refused = block_on(tool.call(serde_json::json!({"name": "deploy"}), &context))
        .expect_err("no directory admits the link yet");
    assert!(refusal_text(&refused).contains("deploy"));

    shared.replace(trogonai_harness_skills::SymlinkAuthorities::from_directories([
        PathBuf::from("/external-store"),
    ]));
    let outcome = block_on(tool.call(serde_json::json!({"name": "deploy"}), &context))
        .expect("the shared directory admits the link");
    assert!(outcome.content.contains("Body of deploy."));
}

#[test]
fn a_resource_the_caller_named_is_read_instead_of_the_skill_itself() {
    let files = MemoryFileSystem::new()
        .with_file(
            "/work/.trogonai-agent/skills/deploy/SKILL.md",
            skill_file("deploy", "Ship it"),
        )
        .with_file("/work/.trogonai-agent/skills/deploy/docs/runbook.md", "Step one.\n");

    let outcome = call(
        files,
        serde_json::json!({"name": "deploy", "resource": "docs/runbook.md"}),
    )
    .expect("a load");

    assert!(outcome.content.contains("resource=\"docs/runbook.md\""));
    assert!(outcome.content.contains("Step one."));
}

#[test]
fn a_name_nobody_advertises_is_a_failure_the_model_reads_rather_than_a_crash() {
    let files = MemoryFileSystem::new();

    let error = call(files, serde_json::json!({"name": "deploy"})).expect_err("a refusal");

    assert!(refusal_text(&error).contains("deploy"));
}

#[test]
fn a_resource_that_is_not_there_says_so_rather_than_naming_an_error_code() {
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/deploy/SKILL.md",
        skill_file("deploy", "Ship it"),
    );

    let error = call(
        files,
        serde_json::json!({"name": "deploy", "resource": "docs/missing.md"}),
    )
    .expect_err("a refusal");

    assert!(refusal_text(&error).starts_with("skill failed: "));
    assert!(refusal_text(&error).contains("could not be read"));
}

#[test]
fn a_catalog_that_was_not_read_whole_warns_alongside_the_skill_it_did_find() {
    let files = MemoryFileSystem::new()
        .with_file(
            "/work/.trogonai-agent/skills/deploy/SKILL.md",
            skill_file("deploy", "Ship it"),
        )
        .with_file("/work/.trogonai-agent/skills/broken/SKILL.md", "---\nname: broken\n");

    let outcome = call(files, serde_json::json!({"name": "deploy"})).expect("a load");

    assert_eq!(notices(&outcome).len(), 1);
    assert!(outcome.content.contains("skill_discovery_warning"));
}

#[test]
fn a_refusal_still_says_what_the_catalog_could_not_read() {
    let files = MemoryFileSystem::new().with_file("/work/.trogonai-agent/skills/broken/SKILL.md", "---\nname: b\n");

    let error = call(files, serde_json::json!({"name": "deploy"})).expect_err("a refusal");

    match error {
        ToolError::Reported { message, observations } => {
            assert!(message.contains("deploy"));
            assert_eq!(observations.context_notices.len(), 1);
        }
        other => panic!("a refusal that reported, got {other:?}"),
    }
}

#[test]
fn a_skills_directory_named_by_convention_says_where_home_is() {
    assert_eq!(
        home_from_skills_dir(Path::new("/home/dev/.trogonai-agent/skills")),
        Some(PathBuf::from("/home/dev"))
    );
}

#[test]
fn a_skills_directory_named_anything_else_says_nothing_about_home() {
    assert_eq!(home_from_skills_dir(Path::new("/opt/trogonai/skills")), None);
    assert_eq!(home_from_skills_dir(Path::new("/home/dev/.trogonai-agent")), None);
    assert_eq!(home_from_skills_dir(Path::new(".trogonai-agent/skills")), None);
}

#[test]
fn a_host_that_cannot_say_where_home_is_falls_back_to_the_directory_it_was_given() {
    let tool = SkillTool::new("/home/dev/.trogonai-agent/skills", policy());
    let mut context = context(MemoryFileSystem::new());
    context.home = None;

    assert_eq!(tool.home_for(&context), Some(PathBuf::from("/home/dev")));
}

#[test]
fn preparation_refuses_a_stale_skill_location_before_reading() {
    fn skill(name: &str, path: &str) -> Skill {
        Skill::new(
            SkillName::new(name).expect("test name"),
            "description".to_owned(),
            PathBuf::from(path),
            SkillSource::GlobalTrogonai,
        )
        .with_read_authority(PathBuf::from("/skills"))
    }

    let skills = [skill("original", "/skills/workflow")];
    let roots = [Path::new("/skills")];
    let retained = RetainedSkillCatalog {
        locations: SkillLocations {
            namespace: 7,
            roots: &roots,
        },
        skills: &skills,
        diagnostics: &[],
    };
    let tool = SkillTool::new("/home/dev/.trogonai-agent/skills", policy());
    let context = context(MemoryFileSystem::new());
    let preparation = block_on(prepare_skill(
        &tool,
        &serde_json::json!({"location":"skill:0000000000000006:0/workflow"}),
        &context,
        Some(&retained),
    ))
    .expect("preparation runs");

    let CallPreparation::Failure(failure) = preparation else {
        panic!("expected a stale refusal");
    };
    assert!(failure.model_output.contains("StaleSkillLocation"));
}

#[test]
fn a_call_cancelled_before_discovery_never_reads_a_skill_that_exists() {
    // Proves the check changes the outcome, not merely that `context.cancel` is reachable:
    // the same skill loads fine when the token is left uncancelled (see the sibling test
    // below).
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/deploy/SKILL.md",
        skill_file("deploy", "Ship it"),
    );
    let tool = SkillTool::new("/home/dev/.trogonai-agent/skills", policy());
    let context = context(files);
    context.cancel.cancel();

    let error = block_on(tool.call(serde_json::json!({"name": "deploy"}), &context))
        .expect_err("a cancelled call is refused, not served stale work");

    assert!(matches!(error, ToolError::Cancelled), "got {error:?}");
}

#[test]
fn an_uncancelled_call_with_the_same_arguments_still_loads_the_skill() {
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/deploy/SKILL.md",
        skill_file("deploy", "Ship it"),
    );

    let outcome = call(files, serde_json::json!({"name": "deploy"})).expect("a load");

    assert!(outcome.content.contains("Body of deploy."));
}

#[test]
fn a_call_cancelled_after_selection_is_still_stopped_before_the_read() {
    // A call that already resolved a skill (the `resolved` branch, which never calls
    // `prepare_input` again) must still be stopped here, before `load_selected` reads the
    // file. Collapsing this into a single check at the top of `prepare_input` would miss
    // exactly this path.

    let skill = Skill::new(
        SkillName::new("deploy").expect("test name"),
        "description".to_owned(),
        PathBuf::from("/work/.trogonai-agent/skills/deploy"),
        SkillSource::WorkspaceShared,
    );
    let prepared = PreparedSkill {
        skill,
        diagnostics: Vec::new(),
    };
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/deploy/SKILL.md",
        skill_file("deploy", "Ship it"),
    );
    let tool = SkillTool::new("/home/dev/.trogonai-agent/skills", policy());
    let context = context(files);
    context.cancel.cancel();
    let input = SkillArguments::from_value(&serde_json::json!({"name": "deploy"})).expect("valid arguments");

    let error = block_on(tool.load_input(SkillHost::from(&context.host), &context, &input, Some(&prepared), None))
        .expect_err("a cancelled call is refused even once a skill was already selected");

    assert!(matches!(error, ToolError::Cancelled), "got {error:?}");
}
