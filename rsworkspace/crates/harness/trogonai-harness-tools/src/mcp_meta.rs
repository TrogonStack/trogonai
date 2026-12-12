//! The two meta-tools that let a model reach the dynamic MCP catalogue.

use crate::tool_schema::{ObjectSchema, Property, shipped_name};
use std::future::{Future, poll_fn};
use std::sync::Arc;
use std::task::Poll;

use async_trait::async_trait;
use trogonai_harness_contracts::tool::PermissionTarget;
use trogonai_harness_contracts::{Tool, ToolContext, ToolError, ToolOutcome, ToolSpec};
use trogonai_harness_mcp::runtime::CatalogReadCancellation;
use trogonai_harness_tooling::mcp_dispatch::{Catalog, CatalogAccess, run_search, run_select};
use trogonai_harness_tooling::mcp_dispatch_args::{MCP_DISPATCH_RISK, decode_search, decode_select};
use trogonai_harness_tooling::mcp_features::{
    FeatureCaller, FeatureSupport, MCP_FEATURES_RISK, decode as decode_features, run as run_features,
};
use trogonai_harness_types::ToolName;

mod constants;
use constants::{
    LIMIT_DESCRIPTION, MCP_FEATURES_DESCRIPTION, MCP_SEARCH_TOOLS_DESCRIPTION, MCP_SELECT_TOOL_DESCRIPTION,
    NAME_DESCRIPTION, QUERY_DESCRIPTION,
};

/// The name `mcp_search_tools` is advertised under.
fn search_tool_name() -> ToolName {
    const { shipped_name("mcp_search_tools") }
}

/// The name `mcp_select_tool` is advertised under.
fn select_tool_name() -> ToolName {
    const { shipped_name("mcp_select_tool") }
}

/// The name `mcp_features` is advertised under.
fn features_tool_name() -> ToolName {
    const { shipped_name("mcp_features") }
}

async fn read_catalogue(
    context: &ToolContext,
    catalog: Option<&dyn Catalog>,
    read: impl Future<Output = Result<ToolOutcome, ToolError>>,
) -> Result<ToolOutcome, ToolError> {
    let policy = catalog.map_or(CatalogReadCancellation::SettleStarted, Catalog::read_cancellation);
    let mut read = Box::pin(read);
    let mut cancelled = Some(Box::pin(context.cancel.cancelled()));
    let mut started = false;
    poll_fn(|task| {
        if cancelled
            .as_mut()
            .is_some_and(|waiter| waiter.as_mut().poll(task).is_ready())
        {
            cancelled = None;
            if !started || policy == CatalogReadCancellation::DropSafe {
                return Poll::Ready(Err(ToolError::Cancelled));
            }
        }
        started = true;
        let outcome = read.as_mut().poll(task);
        if outcome.is_ready() && context.cancel.is_cancelled() {
            Poll::Ready(Err(ToolError::Cancelled))
        } else {
            outcome
        }
    })
    .await
}

/// Searches the dynamic MCP catalogue's metadata.
pub struct McpSearchToolsTool {
    spec: ToolSpec,
    catalog: Option<Arc<dyn Catalog>>,
}

impl std::fmt::Debug for McpSearchToolsTool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("McpSearchToolsTool")
            .field("catalog", &self.catalog.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for McpSearchToolsTool {
    fn default() -> Self {
        Self::new()
    }
}

impl McpSearchToolsTool {
    /// The tool as it ships, with no catalogue behind it.
    #[must_use]
    pub fn new() -> Self {
        Self {
            spec: ToolSpec {
                name: search_tool_name(),
                description: MCP_SEARCH_TOOLS_DESCRIPTION.into(),
                input_schema: ObjectSchema::open(
                    vec![
                        ("query", Property::string(QUERY_DESCRIPTION)),
                        ("limit", Property::integer(LIMIT_DESCRIPTION)),
                    ],
                    vec!["query"],
                )
                .to_value(),
                risk: MCP_DISPATCH_RISK,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
            catalog: None,
        }
    }

    /// The same tool, searching `catalog`.
    #[must_use]
    pub fn searching(mut self, catalog: Arc<dyn Catalog>) -> Self {
        self.catalog = Some(catalog);
        self
    }
}

#[async_trait(?Send)]
impl Tool for McpSearchToolsTool {
    fn runs_in_parallel(&self) -> bool {
        true
    }

    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let input = decode_search(&arguments)?;
        let catalog = self.catalog.as_ref().map(|held| &**held as &dyn Catalog);
        read_catalogue(
            context,
            catalog,
            run_search(catalog, &input, CatalogAccess::Unrestricted),
        )
        .await
    }
}

/// Puts one dynamic MCP tool's schema in front of the model.
pub struct McpSelectToolTool {
    spec: ToolSpec,
    catalog: Option<Arc<dyn Catalog>>,
}

impl std::fmt::Debug for McpSelectToolTool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("McpSelectToolTool")
            .field("catalog", &self.catalog.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for McpSelectToolTool {
    fn default() -> Self {
        Self::new()
    }
}

impl McpSelectToolTool {
    /// The tool as it ships, with no catalogue behind it.
    #[must_use]
    pub fn new() -> Self {
        Self {
            spec: ToolSpec {
                name: select_tool_name(),
                description: MCP_SELECT_TOOL_DESCRIPTION.into(),
                input_schema: ObjectSchema::open(vec![("name", Property::string(NAME_DESCRIPTION))], vec!["name"])
                    .to_value(),
                risk: MCP_DISPATCH_RISK,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
            catalog: None,
        }
    }

    /// The same tool, selecting out of `catalog`.
    #[must_use]
    pub fn selecting(mut self, catalog: Arc<dyn Catalog>) -> Self {
        self.catalog = Some(catalog);
        self
    }
}

#[async_trait(?Send)]
impl Tool for McpSelectToolTool {
    fn runs_in_parallel(&self) -> bool {
        true
    }

    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let input = decode_select(&arguments)?;
        let catalog = self.catalog.as_ref().map(|held| &**held as &dyn Catalog);
        read_catalogue(
            context,
            catalog,
            run_select(catalog, &input, CatalogAccess::Unrestricted),
        )
        .await
    }
}

/// The `mcp_features` tool, reaching MCP resources, prompts and completion.
pub struct McpFeaturesTool {
    spec: ToolSpec,
    caller: Option<Arc<dyn FeatureCaller>>,
    serves_features: bool,
}

impl std::fmt::Debug for McpFeaturesTool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("McpFeaturesTool")
            .field("caller", &self.caller.is_some())
            .field("serves_features", &self.serves_features)
            .finish_non_exhaustive()
    }
}

impl Default for McpFeaturesTool {
    fn default() -> Self {
        Self::new()
    }
}

impl McpFeaturesTool {
    /// The tool as it ships, with no runtime behind it.
    #[must_use]
    pub fn new() -> Self {
        Self {
            spec: ToolSpec {
                name: features_tool_name(),
                description: MCP_FEATURES_DESCRIPTION.into(),
                input_schema: ObjectSchema::closed(
                    vec![
                        (
                            "action",
                            Property::string("Exact MCP feature operation.").variants(&[
                                "resource_list",
                                "resource_templates",
                                "resource_read",
                                "prompt_list",
                                "prompt_get",
                                "prompt_complete",
                                "resource_complete",
                            ]),
                        ),
                        ("server", Property::string("Exact configured MCP server name.")),
                        (
                            "uri",
                            Property::string("Exact discovered resource URI for resource_read."),
                        ),
                        (
                            "uri_template",
                            Property::string("Exact discovered resource template for resource_complete."),
                        ),
                        (
                            "prompt",
                            Property::string("Exact discovered prompt name for prompt_get or prompt_complete."),
                        ),
                        (
                            "argument",
                            Property::string(
                                "Exact prompt argument or resource-template variable name for completion.",
                            ),
                        ),
                        ("value", Property::string("Current partial value for completion.")),
                        (
                            "arguments",
                            Property::object("String-valued prompt arguments for prompt_get."),
                        ),
                        (
                            "context",
                            Property::object("Optional string-valued sibling arguments for completion context."),
                        ),
                    ],
                    vec!["action", "server"],
                )
                .to_value(),
                risk: MCP_FEATURES_RISK,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
            caller: None,
            serves_features: false,
        }
    }

    /// The same tool, calling through `caller`.
    #[must_use]
    pub fn calling(mut self, caller: Arc<dyn FeatureCaller>) -> Self {
        self.caller = Some(caller);
        self.serves_features = true;
        self
    }

    /// The same tool over a runtime that serves no resources or prompts.
    #[must_use]
    pub fn without_features(mut self) -> Self {
        self.caller = None;
        self.serves_features = true;
        self
    }

    fn support(&self) -> FeatureSupport<'_> {
        match (self.caller.as_ref(), self.serves_features) {
            (Some(caller), _) => FeatureSupport::Available(&**caller),
            (None, true) => FeatureSupport::Unsupported,
            (None, false) => FeatureSupport::NoRuntime,
        }
    }
}

#[async_trait(?Send)]
impl Tool for McpFeaturesTool {
    fn runs_in_parallel(&self) -> bool {
        true
    }

    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let input = decode_features(&arguments)?;
        run_features(self.support(), &input)
    }
}

#[cfg(test)]
mod tests;
