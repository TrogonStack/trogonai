//! Unit tests for the Pi style.

use std::path::{Path, PathBuf};

use serde_json::json;
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_agent::runtime_config::{HistoryStrategy, StepPacing};
use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_contracts::{PermissionMode, PermissionTarget};
use trogonai_harness_gateway::{Capabilities, ChatUrl, GatewayMetadata, GatewayProvider, Reasoning, ReasoningEfforts};
use trogonai_harness_host::NoSecretStore;
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_style::{
    ComposeInputs, InstructionPlacement, OutputShape, SessionFiles, compose, named_reasoning,
};
use trogonai_harness_types::{Credential, ModelId, ReasoningEffort};

use super::{PI_INSTRUCTION_FILES, PI_SYSTEM_PROMPT, pi};

#[test]
fn the_prompt_is_the_identity_and_nothing_else() {
    let paths = SessionFiles::in_directory(Path::new("/profile/sessions/s-1"));

    let policy = (pi().definition)(&paths).policy();

    assert_eq!(
        policy.shared().system_prompt(),
        "You are a coding agent working in the repository at the current directory. You have four tools: read a file, run a bash command, edit a file by replacing exact text, and write a whole file. Prefer reading before editing, keep changes small, and verify them by running the project's own checks. When you are done, reply briefly with what you changed."
    );
    assert_eq!(policy.shared().system_prompt(), PI_SYSTEM_PROMPT);
    assert_eq!(policy.shared().turn_guidance(), "");
    assert_eq!(policy.shared().finish_review(), None);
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
