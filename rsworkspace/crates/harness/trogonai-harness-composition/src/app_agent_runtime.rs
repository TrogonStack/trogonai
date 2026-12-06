//! Interactive application composition for one agent turn.
//!
//! The application boundary selects the queued context snapshot, captures prompt configuration,
//! refreshes project context, loads model identities, and presents tool activity. Admission and
//! execution stay in the tooling and agent crates; subagent turns use the agent's subagent adapter.

use trogonai_harness_agent::context_contract::{
    GatheredContextSnapshot, InitialContextInput, Registry as ContextRegistry,
};
use trogonai_harness_agent::prompt_queue::QueuedPrompt;
use trogonai_harness_agent::runtime_config::{RootAuthority, RuntimeConfig, SystemPreamble};
use trogonai_harness_agent::tool_presentation::ToolActionDescriber;
use trogonai_harness_agent::turn_execution::{TurnExecutionError, TurnRun, TurnRunSeams, run_prompt};
use trogonai_harness_auth::CatalogAccess;
use trogonai_harness_config::PromptPolicy;
use trogonai_harness_contracts::mutation::is_mutation_tool;
use trogonai_harness_gateway::model_catalog::{
    CatalogFailure, CatalogLoader, CatalogOutcome, CatalogRequest, CatalogSource, CatalogView, model_ids,
};
use trogonai_harness_tooling::Registry;
use trogonai_harness_tooling::label::{is_provider_search_alias, web_search_detail};
use trogonai_harness_types::notice::{NoticeTone, SemanticNotice, context_notice_body};
use trogonai_harness_types::{ModelId, ToolCall, ToolName};

/// Whether an advertised, unregistered tool is currently reachable through MCP.
///
/// A trait keeps the capability and its state together.
pub trait DynamicToolAvailability {
    /// Whether `name` can be called now.
    fn has_tool(&self, name: &ToolName) -> bool;
}

/// The application-level agent runtime.
///
/// This is the Rust counterpart of `Runtime(App)`. It borrows the registry and
/// optional MCP capability that lower crates already use rather than rebuilding
/// a ninety-field tool context for every callback.
pub struct AppAgentRuntime<'a> {
    registry: &'a Registry,
    workspace_root: &'a str,
    dynamic_tools: Option<&'a dyn DynamicToolAvailability>,
}

impl<'a> AppAgentRuntime<'a> {
    /// Composes an interactive runtime over the session's tools.
    #[must_use]
    pub const fn new(
        registry: &'a Registry,
        workspace_root: &'a str,
        dynamic_tools: Option<&'a dyn DynamicToolAvailability>,
    ) -> Self {
        Self {
            registry,
            workspace_root,
            dynamic_tools,
        }
    }

    fn describe_state(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        advertised_dynamic_tool_names: &[ToolName],
        state: ToolActionState<'_>,
    ) -> String {
        format_tool_action(
            self.registry,
            self.workspace_root,
            self.dynamic_tools,
            call,
            file_display_path,
            advertised_dynamic_tool_names,
            state,
        )
    }
}

impl ToolActionDescriber for AppAgentRuntime<'_> {
    fn describe(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        self.describe_state(
            call,
            file_display_path,
            advertised_dynamic_tool_names,
            ToolActionState::Active,
        )
    }

    fn describe_completed(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        self.describe_state(
            call,
            file_display_path,
            advertised_dynamic_tool_names,
            ToolActionState::Completed,
        )
    }

    fn describe_denied(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        label: &str,
        advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        self.describe_state(
            call,
            file_display_path,
            advertised_dynamic_tool_names,
            ToolActionState::Denied(label),
        )
    }
}

/// The project context visible to a turn.
///
/// A queued snapshot wins over the app's current snapshot, because changing a
/// file while prompts wait must not change what an already-queued turn sees.
#[must_use]
pub fn model_visible_project_context<'a>(
    context_enabled: bool,
    active: Option<&'a GatheredContextSnapshot>,
    current: &'a GatheredContextSnapshot,
) -> &'a str {
    if !context_enabled {
        return "";
    }
    active.unwrap_or(current).model_visible_text()
}

/// The result of refreshing application project context.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextRefresh {
    /// The newly gathered snapshot, or an empty one when context is disabled.
    pub snapshot: GatheredContextSnapshot,
    /// Warnings the interactive surface should publish once.
    pub notices: Vec<SemanticNotice>,
}

/// Refreshes project context and projects its notices for the interactive UI.
///
/// The old snapshot is replaced by the returned owned value.
pub async fn refresh_project_context(
    enabled: bool,
    registry: &ContextRegistry,
    input: &InitialContextInput<'_>,
) -> ContextRefresh {
    if !enabled {
        return ContextRefresh::default();
    }
    let snapshot = registry.gather_default_snapshot(input).await;
    let notices = snapshot
        .notices
        .iter()
        .map(|notice| {
            SemanticNotice::new("context", NoticeTone::Warning, context_notice_body(notice).into_owned()).only_in_full()
        })
        .collect();
    ContextRefresh { snapshot, notices }
}

/// Builds the turn config from the state captured with a queued prompt.
///
/// In particular, the prompt's settings replace stale live settings. The
/// caller supplies transport, cancellation, workspace, and step-budget values
/// in `config`; this function fills the application-owned preamble, projection,
/// and root-authority fields.
#[must_use]
pub fn configure_queued_prompt(
    mut config: RuntimeConfig,
    queued: &QueuedPrompt,
    prompt_policy: &PromptPolicy,
    skills_section: impl Into<String>,
    explicit_skills_section: impl Into<String>,
    advertised_tools_json: impl Into<String>,
    custom_tool_guidance: impl Into<String>,
) -> RuntimeConfig {
    let model = queued.route.model.as_str();
    config.preamble = SystemPreamble {
        system_prompt: prompt_policy.system_prompt().to_owned(),
        custom_tool_guidance: custom_tool_guidance.into(),
        skills_section: skills_section.into(),
        model_overlay: prompt_policy.model_prompt_overlay(model).map(str::to_owned),
        explicit_skills_section: explicit_skills_section.into(),
        turn_guidance: prompt_policy.turn_guidance().to_owned(),
        definition: Some(prompt_policy.digest()),
    };
    config.advertised_tools_json = advertised_tools_json.into();
    config.settings = queued.agent_settings.clone();
    config.authority = RootAuthority {
        context: queued.root_user_intent_context.clone(),
        ..RootAuthority::root()
    };
    config
}

/// Runs a composed interactive turn through the shared agent driver.
///
/// Snapshot ownership, cancellation settlement, semantic presentation, tool
/// admission, and cleanup are implemented by the typed seams in `trogonai-harness-agent`;
/// this boundary deliberately delegates rather than carrying a second loop.
///
/// # Errors
///
/// Returns the shared turn driver's terminal failure.
pub async fn process_queued_prompt(seams: TurnRunSeams<'_, '_>, turn: TurnRun<'_>) -> Result<(), TurnExecutionError> {
    run_prompt(seams, turn).await
}

/// Loads model identifiers through the shared authenticated/public fallback.
///
/// # Errors
///
/// Returns the catalog failure after all fallback behavior has been exhausted.
pub async fn fetch_model_ids(
    source: &dyn CatalogSource,
    access: CatalogAccess<'_>,
    endpoint: &str,
) -> Result<Vec<ModelId>, CatalogFailure> {
    let request = CatalogRequest {
        access,
        endpoint,
        view: CatalogView::Full,
    };
    match CatalogLoader::new(source).load(&request).await {
        CatalogOutcome::Loaded { catalog, .. } => Ok(model_ids(&catalog)),
        CatalogOutcome::Failed(failed) => Err(failed.failure),
    }
}

#[derive(Debug, Clone, Copy)]
enum ToolActionState<'a> {
    Active,
    Completed,
    Denied(&'a str),
}

fn format_tool_action(
    registry: &Registry,
    workspace_root: &str,
    dynamic_tools: Option<&dyn DynamicToolAvailability>,
    call: &ToolCall,
    file_display_path: Option<&str>,
    advertised_dynamic_tool_names: &[ToolName],
    state: ToolActionState<'_>,
) -> String {
    let name = call.name.as_str();
    if name == "web_search" || is_provider_search_alias(name) {
        return format_web_search_action(call, state);
    }

    let Some(tool) = registry.get(&call.name) else {
        if !matches!(state, ToolActionState::Denied(_))
            && registry.names_dynamic_mcp_tool(&call.name, advertised_dynamic_tool_names)
            && dynamic_tools.is_some_and(|tools| tools.has_tool(&call.name))
        {
            let label = match state {
                ToolActionState::Active => "Running MCP",
                ToolActionState::Completed => "Ran MCP",
                ToolActionState::Denied(_) => unreachable!("denied was excluded above"),
            };
            return format_tool_action_value(label, name);
        }
        return format_missing_spec_tool_action(state, name);
    };

    match registry.run_command_activity(workspace_root, call) {
        Ok(Some(activity)) => {
            let compatibility = activity
                .compatibility_tool
                .filter(|compatible| compatible.spec().name != call.name);
            let label = match compatibility {
                Some(compatible) => state_label(&compatible.presentation(), state).to_owned(),
                None => match state {
                    ToolActionState::Active => "Running".to_owned(),
                    ToolActionState::Completed => "Ran".to_owned(),
                    ToolActionState::Denied(label) => label.to_owned(),
                },
            };
            return format_tool_action_value(&label, &activity.detail);
        }
        Ok(None) => {}
        Err(error) => return error.to_string(),
    }

    if is_mutation_tool(name) {
        let presentation = tool.presentation();
        return format_tool_action_value(
            state_label(&presentation, state),
            file_display_path.unwrap_or(&presentation.label_arg_default),
        );
    }

    let Ok(arguments) = serde_json::from_str::<serde_json::Value>(&call.arguments_json) else {
        return format_invalid_args_tool_action(state, name);
    };
    if !arguments.is_object() {
        return format_invalid_args_tool_action(state, name);
    }
    let presentation = tool.presentation_for(&arguments);
    format_tool_action_value(
        state_label(&presentation, state),
        call.resolved_display_target
            .as_ref()
            .map_or_else(|| presentation.label(&arguments), |target| target.as_str()),
    )
}

fn format_web_search_action(call: &ToolCall, state: ToolActionState<'_>) -> String {
    let Ok(arguments) = serde_json::from_str::<serde_json::Value>(&call.arguments_json) else {
        return format_invalid_args_tool_action(state, call.name.as_str());
    };
    if !arguments.is_object() {
        return format_invalid_args_tool_action(state, call.name.as_str());
    }
    let label = match state {
        ToolActionState::Active => "Searching",
        ToolActionState::Completed => "Searched",
        ToolActionState::Denied(label) => label,
    };
    format_tool_action_value(label, &web_search_detail(&arguments))
}

fn format_missing_spec_tool_action(state: ToolActionState<'_>, name: &str) -> String {
    let label = match state {
        ToolActionState::Active => "Working",
        ToolActionState::Completed => "Completed",
        ToolActionState::Denied(label) => label,
    };
    format_tool_action_value(label, name)
}

fn format_invalid_args_tool_action(state: ToolActionState<'_>, name: &str) -> String {
    match state {
        ToolActionState::Active => "● Working…\x1b[0m".to_owned(),
        ToolActionState::Completed | ToolActionState::Denied(_) => format_missing_spec_tool_action(state, name),
    }
}

fn format_tool_action_value(label: &str, value: &str) -> String {
    format!("● {label}\x1b[0m \x1b[38;5;245m{value}\x1b[0m")
}

fn state_label<'a>(
    presentation: &'a trogonai_harness_contracts::CallPresentation,
    state: ToolActionState<'a>,
) -> &'a str {
    match state {
        ToolActionState::Active => &presentation.action_label,
        ToolActionState::Completed => &presentation.completed_action_label,
        ToolActionState::Denied(label) => label,
    }
}

#[cfg(test)]
#[path = "app_agent_runtime_tests.rs"]
mod tests;
