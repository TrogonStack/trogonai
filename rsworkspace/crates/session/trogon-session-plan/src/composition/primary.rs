use sha2::{Digest as _, Sha256};

use super::ManagedPrimaryModelResolver;
use crate::{
    PlanError, shape,
    wire::{agent, plan},
};

/// Projects a managed primary model from original `ModelSelection` settings.
///
/// Construction retains the project, revision and route the caller already
/// authorized. [`ManagedPrimaryModelResolver::resolve_primary`] then requires
/// the authenticated Agent configuration to name that exact revision and
/// project, carry the `ModelSelection` type URL, match the route's settings
/// bytes digest, and agree with the catalog pin's version and definition.
#[derive(Clone)]
pub struct ManagedPrimaryResolver {
    project_id: String,
    revision: agent::AgentRevisionRef,
    route: plan::ResolvedModelRoute,
}

impl ManagedPrimaryResolver {
    /// Bind independently authorized project, revision and route pins.
    ///
    /// The caller must already have authorized these inputs. This constructor
    /// checks pin structure. Catalog and credential policy remain with the issuer.
    pub fn new(
        project_id: impl Into<String>,
        revision: agent::AgentRevisionRef,
        route: plan::ResolvedModelRoute,
    ) -> Result<Self, PlanError> {
        let project_id = project_id.into();
        shape::bounded(&project_id, 128)?;
        shape::bounded(&revision.agent_id, 128)?;
        if revision.revision_number == 0 {
            return Err(PlanError::InvalidPlan);
        }
        let configuration = revision
            .configuration
            .configuration_digest
            .as_option()
            .ok_or(PlanError::InvalidPlan)?;
        shape::digest(&configuration.algorithm, &configuration.value)?;
        let digest = route.model_selection_digest.as_option().ok_or(PlanError::InvalidPlan)?;
        shape::digest(&digest.algorithm, &digest.value)?;
        let pin = route.catalog_pin.as_option().ok_or(PlanError::InvalidPlan)?;
        shape::bounded(&pin.version_ref.model_id, 128)?;
        shape::bounded(&pin.version_ref.version, 128)?;
        let definition = pin.definition_digest.as_option().ok_or(PlanError::InvalidPlan)?;
        shape::digest(&definition.algorithm, &definition.value)?;
        Ok(Self {
            project_id,
            revision,
            route,
        })
    }

    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    pub fn revision(&self) -> &agent::AgentRevisionRef {
        &self.revision
    }

    pub fn route(&self) -> &plan::ResolvedModelRoute {
        &self.route
    }
}

impl ManagedPrimaryModelResolver for ManagedPrimaryResolver {
    fn resolve_primary(
        &self,
        original: &agent::AgentConfiguration,
        revision: &agent::AgentRevisionRef,
        project_id: &str,
    ) -> Result<plan::ResolvedModel, PlanError> {
        if revision != &self.revision || project_id != self.project_id {
            return Err(PlanError::OriginalSourceMismatch);
        }
        let settings = original.settings.as_option().ok_or(PlanError::OriginalSourceMismatch)?;
        if settings.type_url != agent::ModelSelection::TYPE_URL {
            return Err(PlanError::UnsupportedRuntime);
        }
        let expected = self
            .route
            .model_selection_digest
            .as_option()
            .ok_or(PlanError::InvalidPlan)?;
        let actual = Sha256::digest(settings.value.as_ref());
        if expected.algorithm != "sha256" || expected.value.as_slice() != actual.as_slice() {
            return Err(PlanError::DigestMismatch);
        }
        let selection = decode_selection(settings.value.as_ref())?;
        let pin = self.route.catalog_pin.as_option().ok_or(PlanError::InvalidPlan)?;
        if selection.version_ref != pin.version_ref || selection.definition_digest != pin.definition_digest {
            return Err(PlanError::InvalidPlan);
        }
        Ok(plan::ResolvedModel {
            selection: selection.into(),
            route: self.route.clone().into(),
        })
    }
}

pub(super) fn decode_selection(bytes: &[u8]) -> Result<agent::ModelSelection, PlanError> {
    if bytes.is_empty() || bytes.len() > 32768 {
        return Err(PlanError::Limit);
    }
    super::managed::managed_decoder()?.decode_original(bytes)
}
