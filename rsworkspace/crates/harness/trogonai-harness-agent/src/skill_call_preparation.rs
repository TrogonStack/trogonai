//! Selecting a skill call before the skill tool executes it.

use async_trait::async_trait;
use trogonai_harness_skills::{CallPreparation, ExecuteOutput, SkillLocations};
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::ToolCall;

use crate::tool_contracts::ToolExecutionResult;

/// Why skill preparation stopped the turn instead of returning a failure output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SkillPrepareError {
    /// The turn was cancelled while preparation ran.
    #[error("cancelled")]
    Cancelled,
}

/// Where a running turn resolves skill calls against the startup catalog.
#[async_trait(?Send)]
pub trait SkillCallPreparer {
    /// Selects one skill without reading it yet.
    async fn prepare_skill_call(
        &self,
        call: &ToolCall,
        locations: Option<&SkillLocations<'_>>,
    ) -> Result<CallPreparation, SkillPrepareError>;
}

/// Selects a skill when the registered tool supports preparation and a host seam exists.
///
/// Returns `None` when the call is not a skill tool or nobody can prepare it.
pub async fn prepare_skill_call(
    registry: &Registry,
    preparer: Option<&dyn SkillCallPreparer>,
    call: &ToolCall,
    locations: Option<&SkillLocations<'_>>,
) -> Result<Option<CallPreparation>, SkillPrepareError> {
    if registry.get(&call.name).is_none() || call.name.as_str() != "skill" {
        return Ok(None);
    }
    let Some(preparer) = preparer else {
        return Ok(None);
    };
    preparer.prepare_skill_call(call, locations).await.map(Some)
}

/// Turns a skill preparation failure into the tool result the loop records.
#[must_use]
pub fn skill_preparation_failure(output: ExecuteOutput) -> ToolExecutionResult {
    let mut result = ToolExecutionResult::failure(output.model_output);
    if let Some(notice) = output.notice {
        result.context_notices.push(notice);
    }
    if let Some(notice) = output.diagnostic_notice {
        result.context_notices.push(notice);
    }
    result
}

#[cfg(test)]
mod tests;
