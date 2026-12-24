//! Selecting a skill before it is read.

use std::path::PathBuf;

use async_trait::async_trait;
use trogonai_harness_contracts::ToolContext;
use trogonai_harness_types::{ToolCall, ToolName};

use crate::registry::Registry;

/// Startup skill sections retained for one turn.
///
/// Explicit prompt sections are assembled in `trogonai-harness-skills`; this crate holds only
/// the catalog locations skill-call preparation reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreparedSkills {
    /// Stable handles for `skill:` locations when a startup catalog was built.
    pub catalog: Option<PreparedSkillCatalog>,
}

/// Roots and namespace for one rendered startup catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedSkillCatalog {
    /// Changes whenever the catalog identity changes.
    pub namespace: u64,
    /// Root directories indexed in location strings.
    pub roots: Vec<PathBuf>,
}

impl PreparedSkillCatalog {
    /// Borrowed locations for [`prepare_skill_call`].
    #[must_use]
    pub fn locations(&self) -> SkillLocations<'_> {
        SkillLocations {
            namespace: self.namespace,
            roots: &self.roots,
        }
    }
}

/// Context notices a built startup catalog wants recorded before the turn runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SkillCatalogNotices {
    /// What a limit did to the catalog.
    pub notice: Option<String>,
    /// What discovery could not read.
    pub diagnostic_notice: Option<String>,
}

impl SkillCatalogNotices {
    /// Appends the prepared notices in delivery order.
    pub fn extend_into(&self, notices: &mut Vec<String>) {
        if let Some(notice) = &self.notice {
            notices.push(notice.clone());
        }
        if let Some(notice) = &self.diagnostic_notice {
            notices.push(notice.clone());
        }
    }
}

/// What a built startup catalog exposes to the composition layer.
pub trait BuiltSkillCatalog {
    /// Context notices the orchestrator pushes before continuing.
    fn notices(&self) -> SkillCatalogNotices;
    /// Location handles carried into skill-call preparation.
    fn catalog(&self) -> PreparedSkillCatalog;
}

/// Whether a startup catalog section should be built.
#[must_use]
pub fn should_build_skill_catalog(skills_len: usize, diagnostics_len: usize) -> bool {
    skills_len > 0 || diagnostics_len > 0
}

/// Builds a startup catalog and collects the notices it wants pushed.
///
/// The composition layer supplies the section builder so this crate does not depend on
/// `trogonai-harness-skills`.
pub fn prepare_skill_catalog<C: BuiltSkillCatalog>(
    skills_len: usize,
    diagnostics_len: usize,
    build: impl FnOnce() -> C,
) -> (C, Vec<String>) {
    let section = build();
    let mut notices = Vec::new();
    section.notices().extend_into(&mut notices);
    debug_assert!(should_build_skill_catalog(skills_len, diagnostics_len));
    (section, notices)
}

/// Where `skill:` locations resolve against a retained startup catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkillLocations<'a> {
    /// Namespace the location strings belong to.
    pub namespace: u64,
    /// Roots that bound those locations.
    pub roots: &'a [PathBuf],
}

/// A skill chosen for execution, with the diagnostics the catalog carried.
///
/// Enough for a caller to attach a resolved binding to a call and for a skill
/// tool to load the file without re-resolving the name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedSkillBinding {
    /// Canonical name from the skill file.
    pub skill_name: String,
    /// Absolute path to the skill's primary file.
    pub skill_path: PathBuf,
    /// What discovery could not read when this was prepared.
    pub diagnostics: Vec<String>,
}

/// Either a skill ready to read, or the refusal that says why not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillCallPreparation {
    /// A skill was found in the catalog.
    Selected(PreparedSkillBinding),
    /// Nothing to read, and what the model is told instead.
    Failure(SkillPreparationFailure),
}

/// What a failed preparation tells the model and the transcript.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SkillPreparationFailure {
    /// Body the model reads.
    pub model_output: String,
    /// Optional context notice for the turn.
    pub notice: Option<String>,
    /// Optional diagnostic notice separate from the model body.
    pub diagnostic_notice: Option<String>,
}

/// What a preparation failure becomes on the execution path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillPreparationFailureResult {
    /// Body the model reads.
    pub model_output: String,
    /// Notices the turn should record beside the failure.
    pub context_notices: Vec<String>,
}

/// Why [`prepare_skill_call`] stopped before a preparation was returned.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PrepareSkillCallError {
    /// The call names no registered tool, or the tool does not prepare skills.
    #[error("unsupported tool")]
    UnsupportedTool,
    /// The caller asked to stop.
    #[error("cancelled")]
    Cancelled,
}

/// Selects a skill without reading it yet.
#[async_trait(?Send)]
pub trait SkillCallPreparer: Send + Sync {
    /// Whether this preparer handles the named tool.
    fn handles(&self, name: &ToolName) -> bool;

    /// Resolves the call against `locations` when the runtime retained a catalog.
    ///
    /// # Errors
    ///
    /// Returns [`PrepareSkillCallError::Cancelled`] when the caller asked to stop.
    async fn prepare(
        &self,
        context: &ToolContext,
        call: &ToolCall,
        locations: Option<SkillLocations<'_>>,
    ) -> Result<SkillCallPreparation, PrepareSkillCallError>;
}

/// Selects a skill without reading it yet.
///
/// Returns [`PrepareSkillCallError::UnsupportedTool`] when the call names no registered tool or
/// the preparer does not handle it.
///
/// # Errors
///
/// Propagates [`PrepareSkillCallError::Cancelled`].
pub async fn prepare_skill_call(
    registry: &Registry,
    preparer: &dyn SkillCallPreparer,
    context: &ToolContext,
    call: &ToolCall,
    locations: Option<SkillLocations<'_>>,
) -> Result<SkillCallPreparation, PrepareSkillCallError> {
    if registry.get(&call.name).is_none() || !preparer.handles(&call.name) {
        return Err(PrepareSkillCallError::UnsupportedTool);
    }
    preparer.prepare(context, call, locations).await
}

/// Whether a call might prepare a skill without running it.
#[must_use]
pub fn may_prepare_skill_call(registry: &Registry, preparer: Option<&dyn SkillCallPreparer>, call: &ToolCall) -> bool {
    registry.get(&call.name).is_some() && preparer.is_some_and(|value| value.handles(&call.name))
}

/// Prepares a skill when the orchestrator seam is optional.
///
/// Returns `None` when [`may_prepare_skill_call`] would be false. Cancellation propagates;
/// every other preparer error becomes a failure preparation.
pub async fn prepare_skill_call_if_supported(
    registry: &Registry,
    preparer: Option<&dyn SkillCallPreparer>,
    context: &ToolContext,
    call: &ToolCall,
    locations: Option<SkillLocations<'_>>,
) -> Result<Option<SkillCallPreparation>, PrepareSkillCallError> {
    let Some(preparer) = preparer else {
        return Ok(None);
    };
    if !may_prepare_skill_call(registry, Some(preparer), call) {
        return Ok(None);
    }
    match prepare_skill_call(registry, preparer, context, call, locations).await {
        Ok(preparation) => Ok(Some(preparation)),
        Err(PrepareSkillCallError::Cancelled) => Err(PrepareSkillCallError::Cancelled),
        Err(PrepareSkillCallError::UnsupportedTool) => Ok(None),
    }
}

/// Turns a preparation failure into an execution result shape.
#[must_use]
pub fn skill_preparation_failure(output: SkillPreparationFailure) -> SkillPreparationFailureResult {
    let mut context_notices = Vec::with_capacity(2);
    if let Some(notice) = output.notice {
        context_notices.push(notice);
    }
    if let Some(notice) = output.diagnostic_notice {
        context_notices.push(notice);
    }
    SkillPreparationFailureResult {
        model_output: output.model_output,
        context_notices,
    }
}

#[cfg(test)]
mod tests;
