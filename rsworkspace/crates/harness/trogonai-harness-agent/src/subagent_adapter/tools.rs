//! What a child does when the runtime asks it to run a tool.

use async_trait::async_trait;
use trogonai_harness_mcp::runtime::{Access, LiveViewProvider, ScopedAccess};
use trogonai_harness_permissions::grant::SessionGrant;
use trogonai_harness_subagent::AdmissionSnapshot;
use trogonai_harness_types::{ToolCall, ToolName};

use crate::parallel_execution::ToolRunError;
use crate::runtime_deps::{
    GrantPropagation, ToolAvailability, ToolCallValidation, ToolCallValidator, ToolExecutor, ToolInquiryFailedError,
};
use crate::tool_contracts::{ToolExecutionRequest, ToolExecutionResult};
use crate::tool_runtime::{
    ToolMachine, execute_authorized_with_tool, tool_availability, validate_tool_call_with_access,
};

use super::tool_execution_failure_body;
use trogonai_harness_tooling::mcp_dispatch::{run_search, run_select};

/// What runs a child's tool calls.
///
/// The dynamic tool names sit here rather than on the machine because
/// `crate::tool_runtime::validate_tool_call` takes them beside it, and because what the model
/// was shown is decided at admission while the machine is built from the session.
pub struct ChildTools<'call> {
    machine: &'call ToolMachine<'call>,
    advertised_dynamic_tool_names: &'call [String],
    access: Access<'call>,
    catalog: Option<&'call dyn trogonai_harness_mcp::runtime::DynamicToolCatalog>,
    capability_search: Option<&'call trogonai_harness_tools::capability_search::CapabilitySearchTool>,
}

impl<'call> ChildTools<'call> {
    /// What one call is run against.
    ///
    /// There is deliberately no counterpart for `advertised_dynamic_tool_names`. A seam that
    /// asks the second kind of question has to take the names as an argument, so exposing the
    /// field would only make the wrong source reachable.
    #[must_use]
    pub const fn machine(&self) -> &'call ToolMachine<'call> {
        self.machine
    }

    /// The tools a child admitted to `machine` may be asked to run.
    #[must_use]
    pub const fn new(machine: &'call ToolMachine<'call>, advertised_dynamic_tool_names: &'call [String]) -> Self {
        Self {
            machine,
            advertised_dynamic_tool_names,
            access: Access::Disabled,
            catalog: None,
            capability_search: None,
        }
    }

    pub(crate) const fn access(&self) -> Access<'call> {
        self.access
    }

    /// Supplies the surface's configured catalog projection.
    #[must_use]
    pub fn with_catalog(
        mut self,
        catalog: Option<&'call dyn trogonai_harness_mcp::runtime::DynamicToolCatalog>,
        capability_search: Option<&'call trogonai_harness_tools::capability_search::CapabilitySearchTool>,
    ) -> Self {
        self.catalog = catalog;
        self.capability_search = capability_search;
        self
    }

    /// Restricts this child's MCP calls to their original captured view.
    #[must_use]
    pub fn with_captured_access(
        mut self,
        admission: &'call AdmissionSnapshot,
        live: &'call dyn LiveViewProvider,
    ) -> Self {
        self.access = admission.mcp_view.as_ref().map_or(Access::Disabled, |captured| {
            Access::Scoped(ScopedAccess {
                captured,
                admission_authority_generation: admission.authority_generation,
                live,
                action_authority_generation: 0,
            })
        });
        self
    }
}

#[async_trait(?Send)]
impl ToolCallValidator for ChildTools<'_> {
    /// # Errors
    ///
    /// [`ToolInquiryFailedError`] when a dynamic MCP tool call's admission check
    /// could not reach the runtime it asks; see [`validate_tool_call_with_access`].
    async fn validate(&self, call: &ToolCall) -> Result<ToolCallValidation, ToolInquiryFailedError> {
        let mut access = self.access;
        if self.machine.dispatcher.registry().get(&call.name).is_none() {
            let Access::Scoped(scope) = self.access else {
                return Ok(ToolCallValidation::NotRegistered);
            };
            match trogonai_harness_mcp::server_runtime::access_guard::authorize_live_access(
                self.access,
                scope.captured.runtime_generation,
                trogonai_harness_mcp::access_policy::Target::Tool(call.name.as_str()),
            )
            .await
            {
                Ok(Some(live)) if live.action_authority_generation != 0 => {
                    access = Access::Scoped(ScopedAccess {
                        action_authority_generation: live.action_authority_generation,
                        ..scope
                    });
                }
                _ => return Ok(ToolCallValidation::NotRegistered),
            }
        }
        validate_tool_call_with_access(self.machine, self.advertised_dynamic_tool_names, call, access).await
    }
}

#[async_trait(?Send)]
impl ToolAvailability for ChildTools<'_> {
    /// # Errors
    ///
    /// Static availability reads only the local host.
    async fn unavailable(&self, call: &ToolCall) -> Result<Option<String>, ToolInquiryFailedError> {
        Ok(tool_availability(self.machine, call))
    }
}

#[async_trait(?Send)]
impl ToolExecutor for ChildTools<'_> {
    /// Here the request carries them to the tool itself, so the copy has no destination and
    /// nothing about it can go stale.
    ///
    /// # Errors
    ///
    /// Returns [`ToolRunError`] when the call produced no result at all.
    async fn execute(&self, request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        let access = match self.access {
            Access::Scoped(scope) => {
                let generation = request
                    .live_authority
                    .as_ref()
                    .map_or(0, |authority| authority.generation);
                if generation == 0 {
                    return Err(ToolRunError::Failed(
                        "live child action authority unavailable".to_owned(),
                    ));
                }
                Access::Scoped(ScopedAccess {
                    action_authority_generation: generation,
                    ..scope
                })
            }
            other => other,
        };
        let scoped = self
            .machine
            .dispatcher
            .registry()
            .get(&request.call.name)
            .filter(|_| {
                matches!(
                    request.call.name.as_str(),
                    "mcp_select_tool" | "mcp_search_tools" | "capability_search" | "mcp_features"
                )
            })
            .map(|tool| ScopedCatalogTool {
                original: tool.as_ref(),
                catalog: self.catalog,
                capability_search: self.capability_search,
                access,
            });
        execute_authorized_with_tool(
            self.machine,
            request,
            access,
            scoped
                .as_ref()
                .map(|tool| tool as &dyn trogonai_harness_contracts::Tool),
        )
        .await
    }

    fn format_error(&self, tool_name: &ToolName, error: &ToolRunError) -> String {
        tool_execution_failure_body(tool_name, error)
    }
}

struct ScopedCatalogTool<'a> {
    original: &'a dyn trogonai_harness_contracts::Tool,
    catalog: Option<&'a dyn trogonai_harness_mcp::runtime::DynamicToolCatalog>,
    capability_search: Option<&'a trogonai_harness_tools::capability_search::CapabilitySearchTool>,
    access: Access<'a>,
}

#[async_trait(?Send)]
impl trogonai_harness_contracts::Tool for ScopedCatalogTool<'_> {
    fn spec(&self) -> &trogonai_harness_contracts::ToolSpec {
        self.original.spec()
    }
    fn validate(&self, arguments: &serde_json::Value) -> Result<(), String> {
        self.original.validate(arguments)
    }
    fn is_available(&self, host: &trogonai_harness_host::Host) -> bool {
        self.original.is_available(host)
    }
    fn unavailable_reason(&self, host: &trogonai_harness_host::Host) -> String {
        self.original.unavailable_reason(host)
    }
    fn requires_approval(&self) -> bool {
        self.original.requires_approval()
    }
    fn presentation(&self) -> trogonai_harness_contracts::CallPresentation {
        self.original.presentation()
    }
    fn presentation_for(&self, arguments: &serde_json::Value) -> trogonai_harness_contracts::CallPresentation {
        self.original.presentation_for(arguments)
    }
    async fn call(
        &self,
        arguments: serde_json::Value,
        context: &trogonai_harness_contracts::ToolContext,
    ) -> Result<trogonai_harness_contracts::ToolOutcome, trogonai_harness_contracts::ToolError> {
        match self.spec().name.as_str() {
            "mcp_select_tool" => {
                run_select(
                    self.catalog,
                    &trogonai_harness_tooling::mcp_dispatch_args::decode_select(&arguments)?,
                    self.access,
                )
                .await
            }
            "mcp_search_tools" => {
                run_search(
                    self.catalog,
                    &trogonai_harness_tooling::mcp_dispatch_args::decode_search(&arguments)?,
                    self.access,
                )
                .await
            }
            "capability_search" => match self.capability_search {
                Some(tool) => {
                    tool.call_with_catalog(arguments, context, self.catalog, self.access)
                        .await
                }
                None => Err(trogonai_harness_contracts::ToolError::Failed(
                    "scoped capability catalog unavailable".to_owned(),
                )),
            },
            _ => Err(trogonai_harness_contracts::ToolError::Failed(
                "MCP feature changes are unavailable to children".to_owned(),
            )),
        }
    }
}

/// What a child does with a grant a tool call earned.
///
/// A grant is a person's answer about their own session, and a child has no person watching it
/// and no session of its own to widen: the answer that admitted the child is the whole of its
/// authority for the run.
///
/// Nothing about running a call needs it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UnpropagatedGrants;

#[async_trait(?Send)]
impl GrantPropagation for UnpropagatedGrants {
    async fn retain(&self, _grant: &SessionGrant) {}

    async fn announce(&self, _grant: &SessionGrant) {}
}

#[cfg(test)]
mod tests;
