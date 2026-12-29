//! A style: the choices that make an agent behave one particular way, stated in code.
//!
//! [`compose`] turns those choices into the launch the harness runs. Nothing a
//! style decides is read from settings, environment variables or flags; the
//! profile still supplies the provider, the model and the credentials.

mod constants;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;

use trogonai_harness_agent::builtin_prompt::AgentDefinition;
use trogonai_harness_agent::context_contract::{EmptyContextProvider, Registry as ContextRegistry};
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_agent::model_call_hook::ModelCallHook;
use trogonai_harness_agent::runtime_config::{HistoryStrategy, StepPacing};
use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_config::settings_registry::ConfigSettingError;
use trogonai_harness_contracts::{PermissionMode, Tool};
use trogonai_harness_gateway::{ChatUrl, GatewayProvider};
use trogonai_harness_host::{FileSystem, SecretStore};
use trogonai_harness_tooling::{Mode, Modes, OutputLimit, ReadOnlyTools, Registry, RegistryError};
use trogonai_harness_types::{ModeId, ModelId, ReasoningEffort};

use crate::model_call_plugin::ModelCallPlugin;
use crate::output_shape::OutputShape;
use crate::session_files::SessionFiles;

pub use constants::RAISED_TOOL_RESULT_BYTES;
use constants::{
    EVERY_HISTORY_TURN, MAX_LIST_ENTRIES, MAX_READ_FILE_BYTES, MAX_READ_FILE_LINE_LEN, MAX_READ_FILE_LINES, MODE_ID,
};

/// Builds the hook a style runs around every model call of a session.
pub type CallHookFactory = fn(Arc<dyn FileSystem>, SessionFiles) -> Arc<dyn ModelCallHook>;

/// A reasoning level a style names in its own code.
///
/// Style names are authored with the binary. A name the type refuses is not
/// sent, which is the same as asking for the model's own default.
#[must_use]
pub fn named_reasoning(name: &str) -> ReasoningEffort {
    name.parse().unwrap_or(ReasoningEffort::Auto)
}

/// Everything a style decides about how its agent behaves.
#[derive(Clone)]
pub struct Style {
    /// What the style is called, for messages about it.
    pub name: &'static str,
    /// The definition the system prompt is built from, given where the session keeps its files.
    pub definition: fn(&SessionFiles) -> AgentDefinition,
    /// The only tools the model is offered, each shaping its output with the style's shape.
    pub tools: fn(OutputShape) -> Vec<Arc<dyn Tool>>,
    /// How a tool trims what a command printed.
    pub output: OutputShape,
    /// The guidance files looked for in the workspace root, in the order they are preferred.
    pub instruction_files: &'static [&'static str],
    /// Where the guidance found goes.
    pub instruction_placement: InstructionPlacement,
    /// What happens to history that no longer fits.
    pub history: HistoryStrategy,
    /// Whether the model is told how far into its step budget it is.
    pub pacing: StepPacing,
    /// How tool errors, incomplete answers and budget stops reach the model and caller.
    pub turn_policy: trogonai_harness_agent::runtime_config::TurnPolicy,
    /// The most steps one prompt may take.
    pub steps: MaxAgentSteps,
    /// How hard the style asks the model to think, when the model offers the
    /// choice. [`ReasoningEffort::Auto`] leaves the profile's saved choice in
    /// place.
    pub effort: ReasoningEffort,
    /// Which calls run without asking.
    pub permission: PermissionMode,
    /// Whether the finish-time notes check runs.
    pub notes_review: bool,
    /// The hook run around every model call, when the style has one.
    pub call_hook: Option<CallHookFactory>,
    /// Whether the session makes the side call that names it from its first
    /// prompt, when the profile's `session_titles` setting asks for one.
    pub title_call: bool,
}

/// Where a style puts the workspace guidance it found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstructionPlacement {
    /// In front of the session's first prompt only.
    BeforeFirstPrompt,
    /// In front of every prompt.
    BeforeEveryPrompt,
    /// At the end of the system prompt, under its own heading, and in front
    /// of no prompt.
    InSystemPrompt,
}

impl InstructionPlacement {
    /// Whether the prompt numbered `index`, counting from zero, carries the guidance.
    #[must_use]
    pub const fn applies_to(self, index: u64) -> bool {
        match self {
            Self::BeforeFirstPrompt => index == 0,
            Self::BeforeEveryPrompt => true,
            Self::InSystemPrompt => false,
        }
    }
}

/// What the profile supplies to a composed launch: provider, model, credentials and workspace.
pub struct ComposeInputs<T> {
    /// The model a session starts on.
    pub default_model: ModelId,
    /// How often a failed gateway request is retried.
    pub retry_count: usize,
    /// Where chat requests go.
    pub chat_url: ChatUrl,
    /// Where the model catalog is read from, relative to the gateway.
    pub models_path: &'static str,
    /// The gateway client.
    pub gateway: GatewayProvider<T>,
    /// Where credentials are kept.
    pub secrets: Box<dyn SecretStore>,
    /// The repository the agent works in.
    pub workspace: PathBuf,
}

/// A style that could not be turned into a launch.
#[derive(Debug, thiserror::Error)]
pub enum ComposeError {
    /// Two of the style's tools share a name.
    #[error("the style offers two tools under one name: {0}")]
    Tools(#[from] RegistryError),
    /// A choice the style makes through run settings was refused.
    #[error("the style's run setting {assignment} was refused: {source}")]
    Setting {
        /// The setting as the style states it.
        assignment: String,
        /// Why it was refused.
        source: ConfigSettingError,
    },
    /// The style's own call hook would replace a plugin set on the launch.
    #[error("the style has its own call hook; give the plugin to the open session instead")]
    PluginShadowed,
}

/// Compose a launch that runs `plugin` around every model call.
///
/// # Errors
/// Refuses what [`compose`] refuses, and a style whose own call hook would
/// replace the plugin when its session opens. Give such a style its plugin
/// through [`crate::StyleSession::use_model_call_plugin`].
pub fn compose_with_model_call_plugin<T>(
    style: &Style,
    inputs: ComposeInputs<T>,
    plugin: ModelCallPlugin,
) -> Result<LaunchConfig<T>, ComposeError> {
    if style.call_hook.is_some() {
        return Err(ComposeError::PluginShadowed);
    }
    Ok(compose(style, inputs)?.with_model_call_hook(plugin.hook(None)))
}

/// The launch that runs `style` against what the profile supplies.
///
/// The model is offered only the style's tools; no runtime context, project
/// notes, session history note, skills hint or finish review reaches it; and
/// its system prompt is left empty until the session is opened and the style's
/// definition can name the session's files (see [`crate::StyleSession`]).
///
/// # Errors
/// Refuses a style whose tools share a name, or whose choices a run setting refuses.
pub fn compose<T>(style: &Style, inputs: ComposeInputs<T>) -> Result<LaunchConfig<T>, ComposeError> {
    compose_with_tools(style, inputs, style.tools)
}

/// Compose a launch with a factory that can capture host facts for this session.
///
/// # Errors
/// Refuses duplicate tool names or invalid run settings, just like [`compose`].
pub fn compose_with_tools<T>(
    style: &Style,
    inputs: ComposeInputs<T>,
    factory: impl FnOnce(OutputShape) -> Vec<Arc<dyn Tool>>,
) -> Result<LaunchConfig<T>, ComposeError> {
    let mut tools = Registry::in_registration_order();
    for tool in factory(style.output) {
        tools.register(tool)?;
    }
    let mode = ModeId::from_static(MODE_ID);
    let modes = Modes::new(
        mode.clone(),
        ReadOnlyTools::none(),
        [Mode::new(mode, style.name).confirming(style.permission)],
    );
    let raised = OutputLimit {
        max_bytes: RAISED_TOOL_RESULT_BYTES,
    };
    let mut cfg = LaunchConfig::new(
        inputs.default_model,
        style.steps,
        inputs.retry_count,
        inputs.chat_url,
        inputs.models_path,
        inputs.gateway,
        inputs.secrets,
        AgentDefinition::empty().policy(),
        ContextRegistry::new(Arc::new(EmptyContextProvider)),
        modes,
        MAX_LIST_ENTRIES,
        MAX_READ_FILE_BYTES,
        MAX_READ_FILE_LINES,
        MAX_READ_FILE_LINE_LEN,
        raised,
        raised,
        EVERY_HISTORY_TURN,
    )
    .with_workspace_root_override(inputs.workspace)
    .with_tool_registry(tools)
    .with_composed_tools_only(true)
    .with_inline_tool_results(true)
    .with_allow_acp_mcp(false)
    .with_saved_directories_suppressed(true)
    .with_step_pacing(style.pacing)
    .with_history_strategy(style.history);
    cfg.turn_policy = style.turn_policy;
    cfg.permission_override = Some(style.permission);
    if !style.effort.is_default() {
        cfg.effort_override = Some(style.effort.clone());
    }
    for assignment in run_settings(style) {
        cfg.run_settings
            .push_assignment(&assignment)
            .map_err(|source| ComposeError::Setting { assignment, source })?;
    }
    Ok(cfg)
}

/// The choices a style makes that the harness reads as run settings.
///
/// They sit above whatever the profile saved, so a saved preference cannot
/// bring back something the style left out.
fn run_settings(style: &Style) -> Vec<String> {
    vec![
        "context=false".to_owned(),
        "project_notes=false".to_owned(),
        "session_history=false".to_owned(),
        "prompt_cache_keepalive=false".to_owned(),
        format!("notes_review={}", style.notes_review),
        format!("max_agent_steps={}", style.steps.count()),
        format!("max_tool_result_bytes={RAISED_TOOL_RESULT_BYTES}"),
    ]
}
