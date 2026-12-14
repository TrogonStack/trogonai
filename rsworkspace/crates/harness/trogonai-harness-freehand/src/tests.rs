//! Unit tests for the FreeHand style.

use std::path::{Path, PathBuf};

use serde_json::json;
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_agent::runtime_config::{HistoryStrategy, StepPacing};
use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_gateway::{Capabilities, ChatUrl, GatewayMetadata, GatewayProvider, Reasoning, ReasoningEfforts};
use trogonai_harness_host::NoSecretStore;
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_style::{
    ComposeInputs, FREEHAND_INSTRUCTION_FILES, InstructionPlacement, OutputShape, SessionFiles, compose,
    named_reasoning,
};
use trogonai_harness_types::{Credential, ModelId, ReasoningEffort};

use super::{freehand, system_prompt};

#[test]
fn the_prompt_names_the_session_files_by_absolute_path() {
    let paths = SessionFiles::in_directory(Path::new("/profile/sessions/s-1"));

    assert_eq!(
        system_prompt(&paths),
        "You are working in a software repository through one tool, `bash`, which runs a command in the repository root and returns its output and exit code. Read, edit, build and test by running commands.\n\
         The whole conversation so far is kept as JSON at /profile/sessions/s-1/transcript.json. You may read it, and you may rewrite it to drop or shorten earlier content you no longer need; the next request is built from your edited copy. If the provider refuses an edited copy, the last accepted one comes back and you are told why.\n\
         After each completed step the conversation receives a status note with the step number, context size, tokens, cost and elapsed time. A line in /profile/sessions/s-1/transcript.log records the same call for the host.\n\
         When the task is done, reply with a short summary of what you changed and how you checked it, and make no tool call."
    );
}

#[test]
fn the_definition_holds_the_prompt_and_nothing_else() {
    let paths = SessionFiles::in_directory(Path::new("/profile/sessions/s-1"));

    let policy = (freehand().definition)(&paths).policy();

    assert_eq!(policy.shared().system_prompt(), system_prompt(&paths));
    assert_eq!(policy.shared().turn_guidance(), "");
    assert_eq!(policy.shared().finish_review(), None);
}

#[test]
fn freehand_offers_bash_alone_shaped_to_forty_thousand_characters() {
    let style = freehand();

    let tools = (style.tools)(style.output);

    let names: Vec<String> = tools.iter().map(|tool| tool.spec().name.to_string()).collect();
    assert_eq!(names, ["bash"]);
    assert_eq!(style.output, OutputShape::freehand());
    assert_eq!(
        tools[0].spec().input_schema["required"],
        json!(["command", "description"])
    );
    assert!(tools[0].spec().input_schema["properties"].get("timeout_s").is_some());
    assert!(tools[0].spec().input_schema["properties"].get("timeout").is_none());
}

#[test]
fn freehand_falls_back_to_compaction_near_a_known_window_says_nothing_and_asks_nothing() {
    let style = freehand();

    assert_eq!(
        style.history,
        HistoryStrategy::Fallback {
            reserve: 16_384,
            keep_recent: 20_000,
        }
    );
    assert_eq!(style.pacing, StepPacing::Silent);
    assert_eq!(style.permission, PermissionMode::Yolo);
    assert_eq!(style.steps, MaxAgentSteps::from_count(1_000));
    assert_eq!(style.effort, named_reasoning("high"));
    assert!(!style.notes_review);
    assert!(style.call_hook.is_some(), "the transcript file runs around every call");
    assert!(!style.title_call, "no side call names the session");
    assert_eq!(style.instruction_files, FREEHAND_INSTRUCTION_FILES);
    assert_eq!(style.instruction_placement, InstructionPlacement::BeforeFirstPrompt);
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
    compose(&freehand(), inputs()).expect("FreeHand composes")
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
fn a_freehand_launch_asks_for_high_reasoning_and_a_thousand_headless_steps() {
    let cfg = composed();
    let settings = cfg.run_settings.settings().expect("the settings parse");

    assert_eq!(cfg.effort_override, Some(named_reasoning("high")));
    assert_eq!(cfg.default_agent_step_limit, MaxAgentSteps::from_count(1_000));
    assert_eq!(settings.max_agent_steps, Some(MaxAgentSteps::from_count(1_000)));
    assert_eq!(settings.effort, None, "effort stays a dedicated launch override");
}

#[test]
fn a_freehand_request_sends_high_only_when_the_model_offers_it() {
    let cfg = composed();

    assert_eq!(
        request_reasoning(&cfg, &offering(&["low", "medium", "high"])).as_deref(),
        Some("high")
    );
    assert_eq!(request_reasoning(&cfg, &Capabilities::for_model("offline/model")), None);
    assert_eq!(request_reasoning(&cfg, &offering(&["low", "medium"])), None);
}

#[test]
fn an_explicit_freehand_effort_override_replaces_high() {
    let mut cfg = composed();
    cfg.effort_override = Some(named_reasoning("low"));

    assert_eq!(
        request_reasoning(&cfg, &offering(&["low", "high"])).as_deref(),
        Some("low")
    );
}

#[test]
fn stock_wording_uses_the_freehand_account_fallback_and_description_guidance() {
    let style = freehand();
    let tools = (style.tools)(style.output);
    let spec = tools[0].spec();
    assert!(spec.description.contains("as the current user in the workdir"));
    assert_eq!(
        spec.input_schema["properties"]["timeout_s"]["description"],
        "seconds before the command is killed"
    );
    assert!(
        spec.input_schema["properties"]["description"]["description"]
            .as_str()
            .unwrap()
            .contains("active voice")
    );
}

#[test]
fn account_label_uses_host_precedence_and_rejects_instruction_text() {
    use trogonai_harness_host::MapEnvironment;

    let env = MapEnvironment::new().with("USER", "dev-1").with("LOGNAME", "");
    assert_eq!(super::account_label(&env).as_deref(), Some("dev-1"));
    assert_eq!(
        super::account_label(&env.clone().with("LOGNAME", "a.b_c")).as_deref(),
        Some("a.b_c")
    );
    for invalid in ["new\nmessage", "extra text", &"x".repeat(65)] {
        assert_eq!(super::account_label(&env.clone().with("LOGNAME", invalid)), None);
    }
    assert_eq!(super::account_label(&MapEnvironment::new()), None);
}
