//! Selecting a skill before it is read.
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use trogonai_harness_agent::skill_call_preparation::{SkillCallPreparer, SkillPrepareError};
use trogonai_harness_config::context_limits::Limits;
use trogonai_harness_contracts::ToolError;
use trogonai_harness_skills::{
    CallPreparation, Catalog, Skill, SkillDiagnostic, SkillLocations, build_skill_prompt, prepare_identity,
};
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tools::skill::{RetainedSkillCatalog, SkillArguments};
use trogonai_harness_types::ToolCall;

use super::run::AskContext;

/// The skill catalog one headless run retained when startup finished.
///
/// Owns the slices [`RetainedSkillCatalog`] borrows so a turn can resolve
/// `skill:` locations against the same namespace and roots that advertised them.
pub(crate) struct RetainedStartupSkills {
    pub(crate) skills: Vec<Skill>,
    pub(crate) diagnostics: Vec<SkillDiagnostic>,
    location_namespace: u64,
    location_roots: Vec<PathBuf>,
}

impl RetainedStartupSkills {
    /// Builds a retained catalog from a startup load and the limits in force.
    pub(crate) fn from_loaded(
        skills: Vec<Skill>,
        diagnostics: Vec<SkillDiagnostic>,
        limits: &Limits,
        context_window: Option<u32>,
    ) -> Self {
        let section = build_skill_prompt(&skills, &diagnostics, limits, context_window);
        Self {
            skills,
            diagnostics,
            location_namespace: section.locations.namespace,
            location_roots: section.locations.roots,
        }
    }

    fn as_retained<'a>(&'a self, root_refs: &'a mut Vec<&'a Path>) -> RetainedSkillCatalog<'a> {
        root_refs.clear();
        root_refs.extend(self.location_roots.iter().map(PathBuf::as_path));
        RetainedSkillCatalog {
            locations: SkillLocations {
                namespace: self.location_namespace,
                roots: root_refs,
            },
            skills: &self.skills,
            diagnostics: &self.diagnostics,
        }
    }
}

impl<'ctx, T: trogonai_harness_host::HttpTransport + Clone + 'static> AskContext<'ctx, T> {
    /// Selects a skill without reading it yet.
    ///
    /// # Errors
    ///
    /// Returns [`ToolError`] when the call is not a skill call or the arguments
    /// cannot be read.
    pub(crate) fn prepare_skill_call(&self, call: &ToolCall) -> Result<CallPreparation, ToolError> {
        if call.name.as_str() != "skill" {
            return Err(ToolError::Unsupported(call.name.as_str().to_owned()));
        }
        let arguments: serde_json::Value = serde_json::from_str(&call.arguments_json)
            .map_err(|error| ToolError::InvalidArguments(error.to_string()))?;
        let input = SkillArguments::from_value(&arguments)?;
        let Some(retained) = self.retained_startup_skills.as_ref() else {
            return Ok(CallPreparation::Failure(trogonai_harness_skills::ExecuteOutput {
                model_output: "skill preparation requires a retained catalog".to_owned(),
                ..trogonai_harness_skills::ExecuteOutput::default()
            }));
        };
        let mut root_refs = Vec::new();
        let catalog_ref = retained.as_retained(&mut root_refs);
        let catalog = Catalog {
            skills: catalog_ref.skills,
            diagnostics: catalog_ref.diagnostics,
        };
        prepare_identity(
            catalog,
            input.name.as_deref(),
            input.location.as_deref(),
            OutputLimit {
                max_bytes: self.max_tool_result_bytes,
            },
        )
        .map_err(|_| ToolError::InvalidArguments("skill location is invalid".to_owned()))
    }
}

#[async_trait(?Send)]
impl<'ctx, T: trogonai_harness_host::HttpTransport + Clone + 'static> SkillCallPreparer for AskContext<'ctx, T> {
    async fn prepare_skill_call(
        &self,
        call: &ToolCall,
        _locations: Option<&SkillLocations<'_>>,
    ) -> Result<CallPreparation, SkillPrepareError> {
        match self.prepare_skill_call(call) {
            Ok(preparation) => Ok(preparation),
            Err(ToolError::Cancelled) => Err(SkillPrepareError::Cancelled),
            Err(error) => Ok(CallPreparation::Failure(trogonai_harness_skills::ExecuteOutput {
                model_output: error.to_string(),
                ..trogonai_harness_skills::ExecuteOutput::default()
            })),
        }
    }
}

#[cfg(test)]
mod tests;
