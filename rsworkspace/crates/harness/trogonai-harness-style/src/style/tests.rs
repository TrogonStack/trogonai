//! Unit tests for the `style` module.

use std::path::PathBuf;
use std::sync::Arc;

use trogonai_harness_agent::builtin_prompt::{AgentDefinition, DefinitionPart};
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_agent::runtime_config::{HistoryStrategy, StepPacing};
use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_contracts::{PermissionMode, Tool};
use trogonai_harness_gateway::{ChatUrl, GatewayProvider};
use trogonai_harness_host::NoSecretStore;
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_types::{Credential, ModelId, ToolName};

use super::{ComposeError, ComposeInputs, InstructionPlacement, RAISED_TOOL_RESULT_BYTES, Style, compose};
use crate::bash_tool::BashTool;
use crate::output_shape::OutputShape;
use crate::session_files::SessionFiles;

fn definition(_: &SessionFiles) -> AgentDefinition {
    AgentDefinition::empty().with_part(DefinitionPart::Identity, "You run commands.")
}

fn bash_only(shape: OutputShape) -> Vec<Arc<dyn Tool>> {
    vec![Arc::new(BashTool::new(shape))]
}

fn bash_twice(shape: OutputShape) -> Vec<Arc<dyn Tool>> {
    vec![Arc::new(BashTool::new(shape)), Arc::new(BashTool::new(shape))]
}

fn style() -> Style {
    Style {
        name: "Test style",
        definition,
        tools: bash_only,
        output: OutputShape::freehand(),
        instruction_files: &["AGENTS.md"],
        instruction_placement: InstructionPlacement::BeforeFirstPrompt,
        history: HistoryStrategy::Whole,
        pacing: StepPacing::Silent,
        steps: MaxAgentSteps::from_count(7),
        permission: PermissionMode::Yolo,
        notes_review: false,
        call_hook: None,
        title_call: false,
    }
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

fn composed(style: &Style) -> LaunchConfig<OfflineTransport> {
    compose(style, inputs()).expect("the style composes")
}

#[test]
fn a_composed_launch_offers_the_style_tools_and_nothing_else() {
    let cfg = composed(&style());

    let names: Vec<&ToolName> = cfg.tool_registry.names().collect();
    assert_eq!(names, [&ToolName::from_static("bash")]);
    assert!(cfg.composed_tools_only, "no built-in tool joins the style's own");
    assert!(!cfg.allow_acp_mcp, "no client MCP server joins the style's own tools");
}

#[test]
fn a_composed_launch_carries_no_prompt_context_or_finish_review_of_its_own() {
    let cfg = composed(&style());

    assert_eq!(cfg.prompt_policy.shared().system_prompt(), "");
    assert_eq!(cfg.prompt_policy.shared().turn_guidance(), "");
    assert_eq!(cfg.prompt_policy.shared().finish_review(), None);
    assert!(cfg.saved_directories_suppressed);
    assert_eq!(cfg.workspace_root_override, Some(PathBuf::from("/work")));
}

#[test]
fn a_composed_launch_paces_keeps_history_and_permits_as_the_style_says() {
    let cfg = composed(&style());

    assert_eq!(cfg.step_pacing, StepPacing::Silent);
    assert_eq!(cfg.history_strategy, HistoryStrategy::Whole);
    assert_eq!(cfg.permission_override, Some(PermissionMode::Yolo));
    assert_eq!(cfg.default_agent_step_limit, MaxAgentSteps::from_count(7));
    assert_eq!(cfg.max_history_turns, 0, "zero keeps every turn of history");
}

#[test]
fn a_composed_launch_keeps_more_tool_output_than_the_style_shapes() {
    let cfg = composed(&style());

    assert_eq!(cfg.max_tool_result_bytes.max_bytes, RAISED_TOOL_RESULT_BYTES);
    assert_eq!(cfg.max_command_output_bytes.max_bytes, RAISED_TOOL_RESULT_BYTES);
}

#[test]
fn a_composed_launch_states_the_style_choices_above_saved_settings() {
    let mut reviewing = style();
    reviewing.notes_review = true;

    let settings = composed(&reviewing)
        .run_settings
        .settings()
        .expect("the settings parse");

    assert_eq!(settings.context, Some(false));
    assert_eq!(settings.project_notes, Some(false));
    assert_eq!(settings.session_history, Some(false));
    assert_eq!(settings.prompt_cache_keepalive, Some(false));
    assert_eq!(settings.notes_review, Some(true));
    assert_eq!(settings.max_agent_steps, Some(MaxAgentSteps::from_count(7)));
    assert_eq!(settings.max_tool_result_bytes, Some(RAISED_TOOL_RESULT_BYTES));
}

#[test]
fn a_style_whose_tools_share_a_name_does_not_compose() {
    let mut twice = style();
    twice.tools = bash_twice;

    let refused = compose(&twice, inputs());

    assert!(matches!(refused, Err(ComposeError::Tools(_))));
}

#[test]
fn guidance_placed_before_the_first_prompt_reaches_only_that_one() {
    assert!(InstructionPlacement::BeforeFirstPrompt.applies_to(0));
    assert!(!InstructionPlacement::BeforeFirstPrompt.applies_to(1));
    assert!(InstructionPlacement::BeforeEveryPrompt.applies_to(0));
    assert!(InstructionPlacement::BeforeEveryPrompt.applies_to(5));
}

#[test]
fn guidance_placed_in_the_system_prompt_reaches_no_prompt() {
    assert!(!InstructionPlacement::InSystemPrompt.applies_to(0));
    assert!(!InstructionPlacement::InSystemPrompt.applies_to(1));
}
