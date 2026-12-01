//! Selecting a skill without reading it yet.

use std::path::Path;

use trogonai_harness_tooling::limits::OutputLimit;

use crate::contract::ExecuteOutput;
use crate::diagnostic::SkillDiagnostic;
use crate::invocation::{
    Catalog, SkillExecution, SkillOutput, attach_discovery_notice, discovery_notice, primary_budget,
};
use crate::invocation_error::{ambiguous_skill, exact_skill_not_found, missing_skill, skill_location_mismatch};
use crate::skill::{Skill, SkillResolution, resolve_skill};

/// A skill chosen for execution, with the diagnostics the catalog carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedSkill {
    /// The skill that was selected.
    pub skill: Skill,
    /// What discovery could not read when this was prepared.
    pub diagnostics: Vec<SkillDiagnostic>,
}

/// Either a skill ready to read, or the refusal that says why not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallPreparation {
    /// A skill was found in the catalog.
    Selected(PreparedSkill),
    /// Nothing to read, and what the model is told instead.
    Failure(ExecuteOutput),
}

/// Why a location-only preparation was refused before the catalog was consulted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a skill location was required but none was given")]
pub struct MissingSkillLocationError;

/// The former name of [`MissingSkillLocationError`].
pub type MissingSkillLocation = MissingSkillLocationError;

/// Selects a skill without loading its instructions.
///
/// When `name` is absent, `location` must be the advertised path of a catalog
/// entry. The returned skill and diagnostics are owned copies, so the caller
/// may keep them after the catalog snapshot moves on.
pub fn prepare_identity(
    catalog: Catalog<'_>,
    name: Option<&str>,
    location: Option<&Path>,
    max_tool_result_bytes: OutputLimit,
) -> Result<CallPreparation, MissingSkillLocationError> {
    let resolution = match name {
        Some(value) => resolve_skill(catalog.skills, value, location),
        None => {
            let path = location.ok_or(MissingSkillLocationError)?;
            catalog
                .skills
                .iter()
                .find(|skill| skill.path() == path)
                .map_or(SkillResolution::NotFound, SkillResolution::Found)
        }
    };

    match resolution {
        SkillResolution::Found(selected) => Ok(CallPreparation::Selected(PreparedSkill {
            skill: selected.clone(),
            diagnostics: catalog.diagnostics.to_vec(),
        })),
        SkillResolution::NotFound => Ok(CallPreparation::Failure(refusal_output(
            catalog,
            match (name, location) {
                (_, Some(path)) => exact_skill_not_found(
                    name.unwrap_or(""),
                    &path.to_string_lossy(),
                    refusal_budget(catalog, max_tool_result_bytes),
                ),
                (Some(value), None) => missing_skill(value, refusal_budget(catalog, max_tool_result_bytes)),
                (None, None) => missing_skill("", refusal_budget(catalog, max_tool_result_bytes)),
            },
            max_tool_result_bytes,
        ))),
        SkillResolution::AmbiguousName => Ok(CallPreparation::Failure(refusal_output(
            catalog,
            ambiguous_skill(
                catalog.skills,
                name.expect("ambiguous resolution requires a name"),
                refusal_budget(catalog, max_tool_result_bytes),
            ),
            max_tool_result_bytes,
        ))),
        SkillResolution::NameLocationMismatch => Ok(CallPreparation::Failure(refusal_output(
            catalog,
            skill_location_mismatch(
                name.expect("mismatch resolution requires a name"),
                &location
                    .expect("mismatch resolution requires a location")
                    .to_string_lossy(),
                refusal_budget(catalog, max_tool_result_bytes),
            ),
            max_tool_result_bytes,
        ))),
    }
}

fn refusal_budget(catalog: Catalog<'_>, max_tool_result_bytes: OutputLimit) -> OutputLimit {
    primary_budget(
        max_tool_result_bytes,
        discovery_notice(catalog.diagnostics, None, None).is_some(),
    )
}

fn refusal_output(catalog: Catalog<'_>, model_output: String, max_tool_result_bytes: OutputLimit) -> ExecuteOutput {
    let notice = discovery_notice(catalog.diagnostics, None, None);
    let failure = attach_discovery_notice(
        SkillExecution::Failure(SkillOutput {
            model_output,
            ..SkillOutput::default()
        }),
        notice,
        Some(max_tool_result_bytes),
    );
    execution_to_output(failure)
}

fn execution_to_output(execution: SkillExecution) -> ExecuteOutput {
    match execution {
        SkillExecution::Loaded(output) | SkillExecution::Failure(output) => ExecuteOutput {
            model_output: output.model_output,
            notice: output.notice,
            diagnostic_notice: output.diagnostic_notice,
            complete: false,
        },
    }
}

#[cfg(test)]
mod tests;
