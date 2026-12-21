//! What the open MCP menu shows beyond server health: the catalog of the
//! section it is on and the preview of the row it opened.

use std::fmt;

use trogonai_harness_config::context_limits::{Limits as ContextLimits, Name as LimitName};
use trogonai_harness_mcp::menu_preview::MenuPreview;
use trogonai_harness_mcp::menu_state::ServerOrder;
use trogonai_harness_mcp::selected_schema::{self, Limits as SchemaLimits};
use trogonai_harness_mcp::server_runtime::catalog::{PromptSummary, ResourceSummary};
use trogonai_harness_mcp::server_runtime::server::McpServer;
use trogonai_harness_mcp::server_runtime::tool_rendering::ContextBound;
use trogonai_harness_tui::mcp_menu_presentation::{McpMenuProjection, McpMenuSection, McpMenuServerRow, McpMenuState};

/// The catalogs and preview the menu's effects have loaded so far.
#[derive(Debug, Default)]
pub(super) struct NativeMcpMenuView {
    tools: Vec<String>,
    resources: Vec<ResourceSummary>,
    resource_templates: Vec<ResourceSummary>,
    prompts: Vec<PromptSummary>,
    preview: Option<MenuPreview>,
    failure: Option<MenuEffectFailure>,
    sign_in: Option<super::native_mcp_authentication::SignInSnapshot>,

    pub(super) details_target: Option<trogonai_harness_mcp::health::ServerSnapshot>,
    pub(super) details_authority: Option<trogonai_harness_mcp::server_runtime::server::ServerAuthority>,
    pub(super) confirmation_authority: Option<trogonai_harness_mcp::server_runtime::server::ServerAuthority>,
    pub(super) confirmation_target: Option<trogonai_harness_mcp::health::ServerSnapshot>,
    pub(super) confirmation_approval: Option<trogonai_harness_mcp::project_config::ProjectMcpApprovalSnapshot>,
}

/// The row a preview was asked for, resolved against what the menu shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PreviewTarget {
    Tool(String),
    Resource(String),
    Prompt(String),
}

/// Why an effect the menu asked for produced nothing to show.
#[derive(Debug)]
pub(super) enum MenuEffectFailure {
    RuntimeUnavailable,
    ServerNotFound,
    ToolNotFound,
    ResourceNotFound,
    PromptNotFound,
    AccessDenied,
    TemplateArgumentsUnsupported,
    Server(String),
}

impl fmt::Display for MenuEffectFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("MCP operation failed: ")?;
        match self {
            Self::RuntimeUnavailable => formatter.write_str("McpRuntimeUnavailable"),
            Self::ServerNotFound => formatter.write_str("McpServerNotFound"),
            Self::ToolNotFound => formatter.write_str("McpToolNotFound"),
            Self::ResourceNotFound => formatter.write_str("McpResourceNotFound"),
            Self::PromptNotFound => formatter.write_str("McpPromptNotFound"),
            Self::AccessDenied => formatter.write_str("McpAccessDenied"),
            Self::TemplateArgumentsUnsupported => formatter.write_str("McpResourceTemplateArgumentsUnsupported"),
            Self::Server(reason) => formatter.write_str(reason),
        }
    }
}

impl NativeMcpMenuView {
    /// Lends the projection the presentation paints, built over `servers`.
    pub(super) fn with_projection<R>(
        &self,
        mut state: McpMenuState,
        health: &trogonai_harness_mcp::health::Snapshot,
        visit: impl FnOnce(&McpMenuProjection<'_>) -> R,
    ) -> R {
        let order = ServerOrder::of(&health.servers);
        let mut servers: Vec<McpMenuServerRow> = order
            .snapshot_indices()
            .iter()
            .map(|index| McpMenuServerRow::from_snapshot(&health.servers[*index]))
            .collect();
        if servers.is_empty()
            && state.screen == trogonai_harness_tui::mcp_menu_presentation::McpMenuScreen::Details
            && let (Some(waiting), Some(target), Some(authority)) =
                (&self.sign_in, &self.details_target, &self.details_authority)
            && !waiting.authority.is_retiring()
            && waiting.authority.id() == authority.id()
            && waiting.server_name == target.configured_name
            && waiting.source == target.source
        {
            servers.push(McpMenuServerRow::from_snapshot(target));
        }
        if state.screen == trogonai_harness_tui::mcp_menu_presentation::McpMenuScreen::Details
            && let Some(target) = &self.details_target
        {
            state.selected_server_index = servers
                .iter()
                .position(|server| server.configured_name == target.configured_name && server.source == target.source)
                .unwrap_or(servers.len());
        }
        let sign_in = self
            .sign_in
            .as_ref()
            .filter(|waiting| {
                !waiting.authority.is_retiring()
                    && state.screen == trogonai_harness_tui::mcp_menu_presentation::McpMenuScreen::Details
                    && servers.get(state.selected_server_index).is_some_and(|server| {
                        server.configured_name == waiting.server_name && server.source == waiting.source
                    })
            })
            .map(|waiting| trogonai_harness_tui::mcp_menu_presentation::McpMenuSignIn {
                server_name: &waiting.server_name,
                source: waiting.source,
                url: waiting.url.as_deref(),
            });
        if state.screen == trogonai_harness_tui::mcp_menu_presentation::McpMenuScreen::Confirm
            && let Some(target) = &self.confirmation_target
        {
            let row = McpMenuServerRow::from_snapshot(target);
            if let Some(selected) = servers.get_mut(state.selected_server_index) {
                *selected = row;
            } else {
                servers.resize(state.selected_server_index + 1, row);
            }
        }
        let tools: Vec<&str> = self.tools.iter().map(String::as_str).collect();
        let feedback = self.failure.as_ref().map(ToString::to_string);
        visit(&McpMenuProjection {
            state,
            servers: &servers,
            attention_start: order.attention_start(),
            tools: &tools,
            resources: &self.resources,
            resource_templates: &self.resource_templates,
            prompts: &self.prompts,
            configuration_issues: &health.configuration_issues,
            preview: self.preview.as_ref().map(MenuPreview::display),
            feedback: feedback.as_deref(),
            sign_in,
            ..McpMenuProjection::default()
        })
    }

    pub(super) fn set_sign_in(&mut self, current: Option<super::native_mcp_authentication::SignInSnapshot>) -> bool {
        let changed = match (&self.sign_in, &current) {
            (None, None) => false,
            (Some(old), Some(new)) => {
                old.server_name != new.server_name
                    || old.source != new.source
                    || old.authority.id() != new.authority.id()
                    || old.url != new.url
            }
            _ => true,
        };
        self.sign_in = current;
        changed
    }

    pub(super) fn has_sign_in(&self) -> bool {
        self.sign_in.as_ref().is_some_and(|waiting| {
            !waiting.authority.is_retiring()
                && self.details_target.as_ref().is_some_and(|target| {
                    target.configured_name == waiting.server_name && target.source == waiting.source
                })
        })
    }

    /// The index in `health.servers` of the server the list shows at
    /// `position`, which is what the menu's selection is.
    pub(super) fn snapshot_index(health: &trogonai_harness_mcp::health::Snapshot, position: usize) -> Option<usize> {
        ServerOrder::of(&health.servers).snapshot_index(position)
    }

    /// Resolves the `selected_index`th row of the section the menu is on.
    pub(super) fn preview_target(
        &self,
        state: McpMenuState,
        selected_index: usize,
    ) -> Result<PreviewTarget, MenuEffectFailure> {
        let health = trogonai_harness_mcp::health::Snapshot::default();
        self.with_projection(state, &health, |projection| match projection.state.section {
            McpMenuSection::Servers => Err(MenuEffectFailure::ServerNotFound),
            McpMenuSection::Tools => projection
                .tool_at(selected_index)
                .map(|name| PreviewTarget::Tool(name.to_owned()))
                .ok_or(MenuEffectFailure::ToolNotFound),
            McpMenuSection::Resources => match projection.resource_at(selected_index) {
                None => Err(MenuEffectFailure::ResourceNotFound),
                Some(item) if item.is_template => Err(MenuEffectFailure::TemplateArgumentsUnsupported),
                Some(item) => Ok(PreviewTarget::Resource(item.uri.clone())),
            },
            McpMenuSection::Prompts => projection
                .prompt_at(selected_index)
                .map(|item| PreviewTarget::Prompt(item.name.clone()))
                .ok_or(MenuEffectFailure::PromptNotFound),
        })
    }

    /// Forgets everything a previous opening loaded.
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    /// A new effect replaces whatever the last one said went wrong.
    pub(super) fn begin_effect(&mut self) {
        self.failure = None;
    }

    pub(super) fn show_tools(&mut self, tools: Vec<String>) {
        self.tools = tools;
    }

    pub(super) fn show_resources(&mut self, resources: Vec<ResourceSummary>, templates: Vec<ResourceSummary>) {
        self.resources = resources;
        self.resource_templates = templates;
    }

    pub(super) fn show_prompts(&mut self, prompts: Vec<PromptSummary>) {
        self.prompts = prompts;
    }

    pub(super) fn show_preview(&mut self, preview: MenuPreview) {
        self.preview = Some(preview);
    }

    pub(super) fn fail(&mut self, failure: MenuEffectFailure) {
        self.failure = Some(failure);
    }

    /// The exact bytes the open preview puts into the composer.
    pub(super) fn insert(&self) -> Option<&str> {
        self.preview.as_ref().map(MenuPreview::insert)
    }

    pub(super) fn preview_display(&self) -> Option<&str> {
        self.preview.as_ref().map(MenuPreview::display)
    }
}

/// A published tool's schema, the way the model would be shown it, as a
/// preview.
pub(super) fn tool_schema_preview(servers: &[McpServer], name: &str) -> Result<MenuPreview, MenuEffectFailure> {
    let tool = servers
        .iter()
        .flat_map(|server| server.connection.tool_catalog.tools.iter())
        .find(|tool| tool.prefixed_name == name)
        .ok_or(MenuEffectFailure::ToolNotFound)?;
    let limits = ContextLimits::default();
    let bound = |name: LimitName| ContextBound {
        effective_bytes: limits.get(name).effective_bytes(),
        source: limits.get(name).source.label(),
    };
    match selected_schema::project(
        tool,
        tool.server_instructions.as_deref(),
        SchemaLimits {
            server_instructions: bound(LimitName::McpServerInstructionsBytes),
            selected_schema: bound(LimitName::McpSelectedSchemaBytes),
        },
    ) {
        trogonai_harness_mcp::runtime::ToolSchemaResult::Selected(payload) => {
            Ok(MenuPreview::of_tool_schema(&payload.model_output))
        }
        trogonai_harness_mcp::runtime::ToolSchemaResult::Rejected(_) => Err(MenuEffectFailure::AccessDenied),
    }
}

#[cfg(test)]
mod tests;
