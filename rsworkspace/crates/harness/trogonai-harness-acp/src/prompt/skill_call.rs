//! Selecting a skill before it is read.

use trogonai_harness_contracts::ToolError;
use trogonai_harness_skills::{CallPreparation, Catalog, prepare_identity};
use trogonai_harness_tools::skill::{RetainedSkillCatalog, SkillArguments};
use trogonai_harness_types::ToolCall;

use crate::prompt::context::AcpContext;

impl<Transport> AcpContext<Transport> {
    /// Selects a skill without reading it yet.
    ///
    /// # Errors
    ///
    /// Returns [`ToolError`] when the call is not a skill call or the arguments
    /// cannot be read.
    pub fn prepare_skill_call(
        &self,
        call: &ToolCall,
        retained: Option<&RetainedSkillCatalog<'_>>,
    ) -> Result<CallPreparation, ToolError> {
        if call.name.as_str() != "skill" {
            return Err(ToolError::Unsupported(call.name.as_str().to_owned()));
        }
        let arguments: serde_json::Value = serde_json::from_str(&call.arguments_json)
            .map_err(|error| ToolError::InvalidArguments(error.to_string()))?;
        let input = SkillArguments::from_value(&arguments)?;
        let Some(retained) = retained else {
            return Ok(CallPreparation::Failure(trogonai_harness_skills::ExecuteOutput {
                model_output: "skill preparation requires a retained catalog".to_owned(),
                ..trogonai_harness_skills::ExecuteOutput::default()
            }));
        };
        let catalog = Catalog {
            skills: retained.skills,
            diagnostics: retained.diagnostics,
        };
        let limit = self.handles().session.settings().max_tool_result_bytes;
        prepare_identity(catalog, input.name.as_deref(), input.location.as_deref(), limit)
            .map_err(|_| ToolError::InvalidArguments("skill location is invalid".to_owned()))
    }
}
