//! Unit tests for the Pi style.

use std::path::{Path, PathBuf};

use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_agent::runtime_config::{HistoryStrategy, StepPacing};
use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_contracts::{PermissionMode, PermissionTarget};
use trogonai_harness_gateway::{Capabilities, ChatUrl, GatewayMetadata, GatewayProvider, Reasoning, ReasoningEfforts};
use trogonai_harness_host::NoSecretStore;
use trogonai_harness_host::memory::{MemoryFileSystem, OfflineTransport};
use trogonai_harness_style::{
    ComposeInputs, InstructionPlacement, InstructionTrust, OpeningDocs, OpeningModel, OutputShape, SessionFiles,
    compose, compose_opening, named_reasoning,
};
use trogonai_harness_types::{ContentHash, Credential, ModelId, ReasoningEffort};

use super::{
    PI_INSTRUCTION_FILES, PI_SYSTEM_PROMPT, pi, pi_append_candidates, pi_instructions, pi_opening,
    pi_replace_candidates, pi_skill_roots,
};

#[test]
fn the_prompt_is_the_identity_and_nothing_else() {
    let paths = SessionFiles::in_directory(Path::new("/profile/sessions/s-1"));

    let policy = (pi().definition)(&paths).policy();

    assert_eq!(policy.shared().system_prompt(), PI_SYSTEM_PROMPT);
    assert_eq!(policy.shared().turn_guidance(), "");
    assert_eq!(policy.shared().finish_review(), None);
}

#[test]
fn pi_default_sections_match_the_pinned_renderer_with_all_host_facts() {
    let cwd = Path::new("/project");
    let files = MemoryFileSystem::new();
    let mut opening = pi_opening(cwd, &[], &[], &[]);
    opening.facts.docs = Some(OpeningDocs {
        readme: Path::new("/package/README.md"),
        docs: Path::new("/package/docs"),
        examples: Path::new("/package/examples"),
    });
    opening.facts.model = Some(OpeningModel {
        id: "demo",
        name: "demo",
        provider: "local",
    });
    let result = block_on(compose_opening(&files, &pi_instructions(cwd), &opening)).unwrap();
    let prompt = result.system_prompt().unwrap();
    assert!(prompt.starts_with(PI_SYSTEM_PROMPT));
    assert!(prompt.ends_with("<cwd>\n/project\n</cwd>"));
    // Derived from the section builder and default tool contributions at Pi 7cf495dd.
    assert_eq!(
        ContentHash::of(prompt.as_bytes()).to_string(),
        "86d6ddffdb50aecb9fa65d7c7bd51d7e4948c3afd51ecb513aa860722f0a7252"
    );
}

#[test]
fn pi_replacement_keeps_addendum_context_and_model_in_order_inside_the_grant() {
    let cwd = Path::new("/project");
    let files = MemoryFileSystem::new()
        .with_file(cwd.join(".pi/SYSTEM.md"), "\u{feff}Custom\n")
        .with_file(cwd.join(".pi/APPEND_SYSTEM.md"), "\u{feff}Extra\n")
        .with_file(cwd.join("AGENTS.md"), "\u{feff}Directions\n");
    let replace = pi_replace_candidates(cwd);
    let append = pi_append_candidates(cwd);
    let mut opening = pi_opening(cwd, &[], &replace, &append);
    opening.facts.model = Some(OpeningModel {
        id: "demo",
        name: "Demo Model",
        provider: "local",
    });
    let mut policy = pi_instructions(cwd);
    policy.trust = InstructionTrust::Trusted;
    let result = block_on(compose_opening(&files, &policy, &opening)).unwrap();
    let path = cwd.join("AGENTS.md");
    let expected = format!(
        "Custom\n\n\n<addendum>\nExtra\n\n</addendum>\n\n<project_context>\nProject-specific instructions and guidelines:\n\n<project_instructions path=\"{}\">\nDirections\n\n</project_instructions>\n</project_context>\n\n<model>\nYou are powered by the model Demo Model (id: demo, provider: local).\n</model>\n\n<cwd>\n/project\n</cwd>",
        path.display()
    );
    assert_eq!(result.system_prompt(), Some(expected.as_str()));
    policy.trust = InstructionTrust::Untrusted;
    let denied = block_on(compose_opening(&files, &policy, &opening)).unwrap();
    let system = denied.system_prompt().unwrap();
    assert!(system.starts_with(PI_SYSTEM_PROMPT));
    for omitted in ["Custom", "Extra", "Directions", "<docs>"] {
        assert!(!system.contains(omitted));
    }
}

#[test]
fn pi_only_lists_skills_when_a_selected_tool_can_read_them() {
    let cwd = Path::new("/project");
    let roots = pi_skill_roots(cwd);
    let files = MemoryFileSystem::new()
        .with_file(
            cwd.join(".pi/skills/review/SKILL.md"),
            "---\nname: review\ndescription: A & <B>\n---\nDetails",
        )
        .with_file(
            cwd.join(".pi/skills/hidden/SKILL.md"),
            "---\nname: hidden\ndescription: hidden\ndisable-model-invocation: true\n---\nDetails",
        );
    let mut opening = pi_opening(cwd, &roots, &[], &[]);
    opening.facts.tools = &["bash"];
    let result = block_on(compose_opening(&files, &pi_instructions(cwd), &opening)).unwrap();
    let prompt = result.system_prompt().unwrap();
    assert!(prompt.contains("<tools>\n- bash: "));
    assert!(!prompt.contains("Use read"));
    assert!(prompt.contains("Use bash to load a skill's file"));
    assert!(prompt.contains("<description>A &amp; &lt;B&gt;</description>"));
    assert!(!prompt.contains("hidden"));
    opening.facts.tools = &["write"];
    let result = block_on(compose_opening(&files, &pi_instructions(cwd), &opening)).unwrap();
    let prompt = result.system_prompt().unwrap();
    assert!(!prompt.contains("<skills>"));
    assert!(!prompt.contains("Use bash"));
    assert!(prompt.contains("<tools>\n- write: "));
}

#[test]
fn pi_offers_read_bash_edit_and_write_shaped_like_a_tail() {
    let style = pi();

    let tools = (style.tools)(style.output);

    let names: Vec<String> = tools.iter().map(|tool| tool.spec().name.to_string()).collect();
    assert_eq!(names, ["read", "bash", "edit", "write"]);
    assert_eq!(style.output, OutputShape::pi());
    let bash = tools
        .iter()
        .find(|tool| tool.spec().name.as_str() == "bash")
        .expect("Pi offers bash");
    assert_eq!(bash.spec().input_schema["required"], json!(["command"]));
    assert!(bash.spec().input_schema["properties"].get("timeout").is_some());
    assert!(bash.spec().input_schema["properties"].get("timeout_s").is_none());
    assert!(bash.spec().input_schema["properties"].get("description").is_none());
    assert!(
        bash.spec().input_schema["properties"]["timeout"]
            .get("default")
            .is_none()
    );
    let edit = tools
        .iter()
        .find(|tool| tool.spec().name.as_str() == "edit")
        .expect("Pi offers edit");
    assert_eq!(edit.spec().input_schema["required"], json!(["path", "edits"]));
    assert_eq!(edit.spec().permission_target, PermissionTarget::ToolName);
}

#[test]
fn pi_summarizes_near_the_window_says_nothing_and_asks_nothing() {
    let style = pi();

    assert_eq!(
        style.history,
        HistoryStrategy::Summarize {
            reserve: 16_384,
            keep_recent: 20_000,
        }
    );
    assert_eq!(style.pacing, StepPacing::Silent);
    assert_eq!(style.permission, PermissionMode::Yolo);
    assert_eq!(style.steps, MaxAgentSteps::Unbounded);
    assert_eq!(style.effort, named_reasoning("medium"));
    assert!(!style.notes_review);
    assert!(style.call_hook.is_none(), "nothing runs around a model call");
    assert!(!style.title_call, "no side call names the session");
    assert_eq!(style.instruction_files, PI_INSTRUCTION_FILES);
    assert_eq!(style.instruction_placement, InstructionPlacement::InSystemPrompt);
}

fn inputs() -> ComposeInputs<OfflineTransport> {
    ComposeInputs {
        default_model: ModelId::new("offline/model").expect("fixed model"),
        retry_count: 0,
        chat_url: ChatUrl::default(),
        models_path: "/models",
        gateway: GatewayProvider::new(
            OfflineTransport,
            Credential::new("offline-placeholder").expect("synthetic placeholder"),
        ),
        secrets: Box::new(NoSecretStore),
        workspace: PathBuf::from("/work"),
    }
}

fn composed() -> LaunchConfig<OfflineTransport> {
    compose(&pi(), inputs()).expect("Pi composes")
}

fn named_effort(name: &str) -> ReasoningEffort {
    name.parse().expect("an effort name")
}

fn offering(efforts: &[&str]) -> Capabilities {
    Capabilities::resolve(
        "offline/model",
        Some(&GatewayMetadata {
            reasoning: Reasoning::declared(true, ReasoningEfforts::new(efforts.iter().copied().map(named_effort))),
            ..GatewayMetadata::default()
        }),
    )
}

fn request_reasoning(cfg: &LaunchConfig<OfflineTransport>, capabilities: &Capabilities) -> Option<String> {
    let effort = cfg.effort_override.clone().unwrap_or_default();
    capabilities
        .provider_options(&effort, false)
        .reasoning
        .as_ref()
        .map(|name| name.as_str().to_owned())
}

#[test]
fn a_pi_launch_asks_for_medium_reasoning_and_keeps_no_style_step_cap() {
    let cfg = composed();
    let settings = cfg.run_settings.settings().expect("the settings parse");

    assert_eq!(cfg.effort_override, Some(named_reasoning("medium")));
    assert_eq!(cfg.default_agent_step_limit, MaxAgentSteps::Unbounded);
    assert_eq!(settings.max_agent_steps, Some(MaxAgentSteps::Unbounded));
    assert_eq!(settings.effort, None, "effort stays a dedicated launch override");
}

#[test]
fn a_pi_request_sends_medium_only_when_the_model_offers_it() {
    let cfg = composed();

    assert_eq!(
        request_reasoning(&cfg, &offering(&["low", "medium", "high"])).as_deref(),
        Some("medium")
    );
    assert_eq!(request_reasoning(&cfg, &Capabilities::for_model("offline/model")), None);
    assert_eq!(request_reasoning(&cfg, &offering(&["low", "high"])), None);
}

#[test]
fn an_explicit_pi_effort_override_replaces_medium() {
    let mut cfg = composed();
    cfg.effort_override = Some(named_reasoning("low"));

    assert_eq!(
        request_reasoning(&cfg, &offering(&["low", "medium"])).as_deref(),
        Some("low")
    );
}

#[test]
fn stock_wording_covers_every_pi_tool_and_nested_edit_parameters() {
    let style = pi();
    let tools = (style.tools)(style.output);
    for (tool, phrase) in tools.iter().zip([
        "Images are sent as attachments.",
        "last 2000 lines or 50KB",
        "unique, non-overlapping region",
        "Automatically creates parent directories.",
    ]) {
        assert!(tool.spec().description.contains(phrase));
    }
    let fields = &tools[2].spec().input_schema["properties"]["edits"]["items"]["properties"];
    assert_eq!(
        fields["newText"]["description"],
        "Replacement text for this targeted edit."
    );
    assert!(
        fields["oldText"]["description"]
            .as_str()
            .unwrap()
            .contains("unique in the original file")
    );
}

#[test]
fn summary_wording_matches_the_pinned_source() {
    let prompt = super::pi().turn_policy.responses_summary.unwrap().prompt.unwrap();
    let active = super::pi()
        .turn_policy
        .responses_summary
        .unwrap()
        .active_prompt
        .unwrap();
    assert_eq!(active.system, prompt.system);
    let digest = |value: &str| trogonai_harness_types::ContentHash::of(value.as_bytes()).to_string();
    assert!(prompt.split.is_none());
    let split = active.split.unwrap();
    assert_eq!(
        split.transcript,
        trogonai_harness_agent::runtime_config::SummaryTranscript::NamedArguments
    );
    assert_eq!(
        digest(&format!("{}text{}", split.prefix, split.suffix)),
        "9330cf629c9e44b131b29260572f087eeeea827b38958a687bff75caf514ad8b"
    );
    assert_eq!(
        digest(active.task),
        "7b0a15be5e0fdcce338ce7c1ef1fdd386faed258cc25d03915a05b05e7a6a183"
    );
    assert_eq!(
        digest(prompt.system),
        "c464889dcfa60441e642f291445b49523f263e6fb2725d0c25075543a2ec3f8f"
    );
    assert_eq!(
        digest(prompt.task),
        "9b00aa68df1a64279bc36e9093367f638701d48ec82e3d08436f65092a515f9b"
    );
}
