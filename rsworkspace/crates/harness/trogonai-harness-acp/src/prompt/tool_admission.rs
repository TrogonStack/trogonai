//! Whether the ACP prompt path will run a call at all, before anything else
//! asks.

use async_trait::async_trait;
use trogonai_harness_agent::runtime_deps::{
    ToolAvailability, ToolCallValidation, ToolCallValidator, ToolInquiryFailed,
};
use trogonai_harness_agent::tool_runtime::{ToolMachine, tool_availability, validate_tool_call};
use trogonai_harness_contracts::ExecutionFailure;
use trogonai_harness_tooling::Modes;
use trogonai_harness_types::{ModeId, ToolCall};

/// What one ACP turn decides about the calls it is asked to run.
///
/// `modes` and `mode` sit apart from `machine` because
/// `trogonai_harness_tooling::modes::Modes::denial` needs the turn's own mode gate, which
/// `ToolContext` does not carry: `ToolContext.mode` is the *permission* mode a call runs under
/// once admitted, not the named mode (`ask`, `auto`, ...) that decides whether it is admitted
/// at all.
pub struct AcpToolAdmission<'call> {
    machine: &'call ToolMachine<'call>,
    modes: &'call Modes,
    mode: &'call ModeId,
    advertised_dynamic_tool_names: &'call [String],
}

impl<'call> AcpToolAdmission<'call> {
    /// The calls one root turn may be asked to run, gated by `mode` ahead of
    /// whatever `machine`'s own dispatcher would otherwise decide.
    #[must_use]
    pub const fn new(
        machine: &'call ToolMachine<'call>,
        modes: &'call Modes,
        mode: &'call ModeId,
        advertised_dynamic_tool_names: &'call [String],
    ) -> Self {
        Self {
            machine,
            modes,
            mode,
            advertised_dynamic_tool_names,
        }
    }
}

#[async_trait(?Send)]
impl ToolCallValidator for AcpToolAdmission<'_> {
    /// # Errors
    ///
    /// [`ToolInquiryFailed`] when a dynamic MCP tool call's admission check could not reach the
    /// runtime it asks; see [`validate_tool_call`].
    async fn validate(&self, call: &ToolCall) -> Result<ToolCallValidation, ToolInquiryFailed> {
        if let Some(denial) = self
            .modes
            .denial(self.machine.dispatcher.registry(), self.mode, &call.name)
        {
            return Ok(ToolCallValidation::Failure(
                ExecutionFailure::blocked_before_use(denial.tool_name().clone(), denial.reason().to_owned()).to_json(),
            ));
        }
        validate_tool_call(self.machine, self.advertised_dynamic_tool_names, call).await
    }
}

#[async_trait(?Send)]
impl ToolAvailability for AcpToolAdmission<'_> {
    /// # Errors
    ///
    /// Never, for the same reason [`AcpToolAdmission::validate`] never fails.
    async fn unavailable(&self, call: &ToolCall) -> Result<Option<String>, ToolInquiryFailed> {
        Ok(tool_availability(self.machine, call))
    }
}

#[cfg(test)]
mod tests;
