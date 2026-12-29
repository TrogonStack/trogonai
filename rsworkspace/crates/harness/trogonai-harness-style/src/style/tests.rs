//! Unit tests for the `style` module.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use trogonai_harness_agent::builtin_prompt::{AgentDefinition, DefinitionPart};
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_agent::model_call_hook::CallMessages;
use trogonai_harness_agent::runtime_config::{HistoryStrategy, StepPacing};
use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_contracts::{PermissionMode, Tool};
use trogonai_harness_gateway::{Capabilities, ChatUrl, GatewayMetadata, GatewayProvider, Reasoning, ReasoningEfforts};
use trogonai_harness_host::NoSecretStore;
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::{Credential, ModelId, ReasoningEffort, ToolName};

use super::{
    ComposeError, ComposeInputs, InstructionPlacement, RAISED_TOOL_RESULT_BYTES, Style, compose, named_reasoning,
};
use crate::bash_tool::{BashPresentation, BashTool};
use crate::edit_tool::{EditPresentation, EditTool};
use crate::model_call_plugin::tests::{call, plugin};
use crate::output_shape::OutputShape;
use crate::read_tool::ReadTool;
use crate::session_files::SessionFiles;
use crate::write_tool::WriteTool;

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
        turn_policy: Default::default(),
        steps: MaxAgentSteps::from_count(7),
        effort: ReasoningEffort::Auto,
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
fn a_named_style_effort_parses_without_falling_back_to_auto() {
    assert_eq!(named_reasoning("high"), named_effort("high"));
    assert_eq!(named_reasoning("medium"), named_effort("medium"));
    assert_eq!(named_reasoning(""), ReasoningEffort::Auto);
}

#[test]
fn a_composed_launch_asks_for_the_reasoning_effort_the_style_prefers() {
    let mut preferring = style();
    preferring.effort = named_effort("high");

    let cfg = composed(&preferring);

    assert_eq!(cfg.effort_override, Some(named_effort("high")));
}

#[test]
fn a_style_that_names_no_effort_leaves_the_profile_choice_in_place() {
    let cfg = composed(&style());

    assert_eq!(cfg.effort_override, None);
}

#[test]
fn an_explicit_effort_override_replaces_the_style_preference() {
    let mut preferring = style();
    preferring.effort = named_effort("high");
    let mut cfg = composed(&preferring);

    cfg.effort_override = Some(named_effort("low"));

    assert_eq!(cfg.effort_override, Some(named_effort("low")));
    assert_eq!(
        request_reasoning(&cfg, &offering(&["low", "high"])).as_deref(),
        Some("low")
    );
}

#[test]
fn a_model_that_offers_the_style_effort_sends_it_on_the_request() {
    let mut preferring = style();
    preferring.effort = named_effort("high");
    let cfg = composed(&preferring);

    assert_eq!(
        request_reasoning(&cfg, &offering(&["low", "medium", "high"])).as_deref(),
        Some("high")
    );
}

#[test]
fn a_model_that_does_not_offer_the_style_effort_sends_none() {
    let mut preferring = style();
    preferring.effort = named_effort("high");
    let cfg = composed(&preferring);

    assert_eq!(request_reasoning(&cfg, &Capabilities::for_model("offline/model")), None);
    assert_eq!(request_reasoning(&cfg, &offering(&["low", "medium"])), None);
}

#[test]
fn a_composed_launch_does_not_put_effort_into_generic_run_settings() {
    let mut preferring = style();
    preferring.effort = named_effort("high");

    let settings = composed(&preferring)
        .run_settings
        .settings()
        .expect("the settings parse");

    assert_eq!(settings.effort, None);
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

fn mixed_tools(presentation: BashPresentation, shape: OutputShape) -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(ReadTool::new(shape)),
        Arc::new(BashTool::presented(presentation, shape)),
        Arc::new(EditTool::presented(EditPresentation::Pi)),
        Arc::new(WriteTool::new().with_receipt(|path, _| format!("Successfully wrote to {path}"))),
    ]
}

fn mixed_freehand_tools(shape: OutputShape) -> Vec<Arc<dyn Tool>> {
    mixed_tools(BashPresentation::FreeHand, shape)
}

fn mixed_pi_tools(shape: OutputShape) -> Vec<Arc<dyn Tool>> {
    mixed_tools(BashPresentation::Pi, shape)
}

fn mixed_style(name: &'static str, tools: fn(OutputShape) -> Vec<Arc<dyn Tool>>) -> Style {
    Style {
        name,
        definition,
        tools,
        output: OutputShape::pi(),
        instruction_files: &["AGENTS.md"],
        instruction_placement: InstructionPlacement::BeforeFirstPrompt,
        history: HistoryStrategy::Shed,
        pacing: StepPacing::Silent,
        turn_policy: Default::default(),
        steps: MaxAgentSteps::from_count(7),
        effort: ReasoningEffort::Auto,
        permission: PermissionMode::Yolo,
        notes_review: false,
        call_hook: None,
        title_call: false,
    }
}

#[test]
fn replacing_only_bash_presentation_changes_declaration_decoding_and_keeps_identity() {
    let freehand_mix = mixed_style("Mixed FreeHand bash", mixed_freehand_tools);
    let pi_mix = mixed_style("Mixed Pi bash", mixed_pi_tools);

    let freehand_cfg = composed(&freehand_mix);
    let pi_cfg = composed(&pi_mix);

    assert_eq!(freehand_cfg.history_strategy, HistoryStrategy::Shed);
    assert_eq!(pi_cfg.history_strategy, HistoryStrategy::Shed);
    assert_eq!(freehand_cfg.permission_override, pi_cfg.permission_override);

    let freehand_tools = (freehand_mix.tools)(freehand_mix.output);
    let pi_tools = (pi_mix.tools)(pi_mix.output);
    let names = |tools: &[Arc<dyn Tool>]| {
        tools
            .iter()
            .map(|tool| tool.spec().name.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&freehand_tools), ["read", "bash", "edit", "write"]);
    assert_eq!(names(&pi_tools), names(&freehand_tools));
    let batch = json!({"path": "notes.txt", "edits": [{"oldText": "a", "newText": "b"}]});
    for tools in [&freehand_tools, &pi_tools] {
        let edit = tools.iter().find(|tool| tool.spec().name.as_str() == "edit").unwrap();
        assert_eq!(edit.spec().input_schema["required"], json!(["path", "edits"]));
        assert!(edit.validate(&batch).is_ok());
    }

    for (left, right) in freehand_tools.iter().zip(pi_tools.iter()) {
        if left.spec().name.as_str() == "bash" {
            continue;
        }
        assert_eq!(left.spec().input_schema, right.spec().input_schema);
        assert_eq!(left.spec().description, right.spec().description);
        assert_eq!(left.spec().risk, right.spec().risk);
        assert_eq!(left.spec().permission_target, right.spec().permission_target);
    }

    let freehand_bash = freehand_tools
        .iter()
        .find(|tool| tool.spec().name.as_str() == "bash")
        .expect("mixed style offers bash");
    let pi_bash = pi_tools
        .iter()
        .find(|tool| tool.spec().name.as_str() == "bash")
        .expect("mixed style offers bash");

    assert_eq!(freehand_bash.spec().name, pi_bash.spec().name);
    assert_eq!(freehand_bash.spec().risk, pi_bash.spec().risk);
    assert_eq!(freehand_bash.spec().permission_target, pi_bash.spec().permission_target);
    assert_eq!(freehand_bash.requires_approval(), pi_bash.requires_approval());
    assert_ne!(freehand_bash.spec().input_schema, pi_bash.spec().input_schema);
    assert_eq!(
        freehand_bash.spec().input_schema["required"],
        json!(["command", "description"])
    );
    assert_eq!(pi_bash.spec().input_schema["required"], json!(["command"]));
    assert!(
        freehand_bash
            .validate(&json!({"command": "ls", "description": "List files"}))
            .is_ok()
    );
    assert!(freehand_bash.validate(&json!({"command": "ls"})).is_ok());
    assert!(pi_bash.validate(&json!({"command": "ls"})).is_ok());
    assert!(
        pi_bash
            .validate(&json!({"command": "ls", "description": "List files"}))
            .is_ok()
    );
}

#[test]
fn composed_tools_keep_factory_order_without_changing_the_ordinary_registry() {
    let mut selected = composed(&mixed_style("Mixed", mixed_pi_tools)).tool_registry;
    let mut ordinary = Registry::new();
    for tool in mixed_pi_tools(OutputShape::pi()) {
        ordinary.register(tool).expect("unique names");
    }
    let names = |registry: &Registry| registry.names().map(ToString::to_string).collect::<Vec<_>>();

    assert_eq!(names(&ordinary), ["bash", "edit", "read", "write"]);
    assert_eq!(names(&selected), ["read", "bash", "edit", "write"]);
    let read = ToolName::from_static("read");
    let tool = selected.get(&read).expect("read registered").clone();
    assert!(selected.register(tool).is_err());
    let removed = selected.remove(&read).expect("read present");
    selected.register(removed).expect("name available again");
    assert_eq!(names(&selected), ["bash", "edit", "write", "read"]);
    let offered: Vec<_> = selected.tools().map(|tool| tool.spec().name.to_string()).collect();
    assert_eq!(offered, names(&selected));
}

#[test]
fn a_launch_runs_a_model_call_plugin_only_when_given_one() {
    assert!(composed(&style()).model_call_hook.is_none());
    let cfg = super::compose_with_model_call_plugin(&style(), inputs(), plugin()).expect("the style composes");
    let hook = cfg.model_call_hook.expect("the plugin is installed");
    let messages = [trogonai_harness_types::Message::user("hello")];
    assert_eq!(
        futures_executor::block_on(hook.before_call(call(3), &messages)),
        CallMessages::Abort
    );

    let mut hooked = style();
    hooked.call_hook = Some(|_, _| plugin().hook(None));
    assert!(matches!(
        super::compose_with_model_call_plugin(&hooked, inputs(), plugin()),
        Err(ComposeError::PluginShadowed)
    ));
}
