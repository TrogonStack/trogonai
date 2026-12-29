//! Explicit, bounded host-supplied skills for direct SDK profiles.
//!
//! SDK profiles expose no skills by default and never probe ambient home,
//! managed, or workspace skill directories. A caller that wants skills in a
//! session builds an immutable, validated [`SkillCatalog`] and attaches it
//! explicitly through [`crate::HostProfile::with_skills`].

use async_trait::async_trait;
use trogonai_harness_contracts::{
    CallPresentation, PermissionTarget, Tool, ToolContext, ToolError, ToolObservations, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_skills::host_catalog::SKILL_TOOL_DESCRIPTION;
pub use trogonai_harness_skills::{HostSkill, SkillCatalog, SkillError, SkillLimits};
use trogonai_harness_skills::{HostSkillReadError, HostSkillReadRequest};
use trogonai_harness_tools::skill::{SkillArguments, skill_presentation};
use trogonai_harness_types::ToolName;

/// Read-only `skill` tool backed strictly by an immutable host [`SkillCatalog`].
///
/// This tool performs no filesystem, environment, credential, or network access.
pub(crate) struct HostSkillTool {
    spec: ToolSpec,
    catalog: SkillCatalog,
}

impl HostSkillTool {
    pub(crate) fn new(catalog: SkillCatalog) -> Self {
        let input_schema = serde_json::json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "From the available skills list." },
                "location": { "type": "string", "description": "As advertised." },
                "resource": { "type": "string", "description": "Relative resource; defaults to SKILL.md." },
                "offset": { "type": "integer", "description": "Byte offset from next_offset." }
            },
            "required": ["name"],
            "additionalProperties": true
        });
        Self {
            spec: ToolSpec {
                name: const { ToolName::from_static("skill") },
                description: SKILL_TOOL_DESCRIPTION.into(),
                input_schema,
                risk: ToolRisk::Reversible,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
            catalog,
        }
    }

    pub(crate) fn spec(&self) -> &ToolSpec {
        &self.spec
    }
}

fn reported_refusal(message: String) -> ToolError {
    ToolError::Reported {
        message,
        observations: Box::new(ToolObservations::default()),
    }
}

#[async_trait(?Send)]
impl Tool for HostSkillTool {
    fn runs_in_parallel(&self) -> bool {
        true
    }

    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn presentation_for(&self, arguments: &serde_json::Value) -> CallPresentation {
        skill_presentation(arguments).unwrap_or_else(|| self.presentation())
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        if context.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let parsed = SkillArguments::from_value(&arguments)?;
        let location = match parsed.location.as_deref() {
            Some(path) => match path.to_str() {
                Some(text) => Some(text),
                None => return Err(reported_refusal("skill location is not valid UTF-8".to_owned())),
            },
            None => None,
        };
        let read = self
            .catalog
            .read(HostSkillReadRequest {
                name: parsed.name.as_deref(),
                location,
                resource: parsed.resource.as_deref(),
                offset: parsed.offset,
            })
            .map_err(|error| match error {
                HostSkillReadError::InvalidResourcePath => ToolError::Failed(error.to_string()),
                HostSkillReadError::NotFound(message)
                | HostSkillReadError::InvalidRequest(message)
                | HostSkillReadError::LimitExceeded(message) => reported_refusal(message),
                HostSkillReadError::InvalidOffset => reported_refusal(error.to_string()),
            })?;

        let mut outcome = ToolOutcome::text(read.content).using_skill(read.skill_use);
        if read.complete {
            outcome = outcome.as_complete_skill();
        }
        Ok(outcome)
    }
}
