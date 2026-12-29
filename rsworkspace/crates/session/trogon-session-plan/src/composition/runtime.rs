use buffa::MessageName;
use sha2::{Digest as _, Sha256};

use crate::{
    PlanError, RuntimePlanInterpreter, shape,
    wire::{agent, plan},
};

/// Identity interpreter for managed `ModelSelection` settings.
///
/// Construction retains registration and working-directory pins the caller
/// already authorized. Projection refuses dependencies, non-empty variables,
/// candidate/work and any working-directory substitution, then returns the
/// original settings bytes under the registered settings contract.
#[derive(Clone)]
pub struct ModelSelectionRuntime {
    implementation: agent::AgentImplementation,
    settings_contract: agent::ConfigurationContractRef,
    parameters_contract: agent::ConfigurationContractRef,
    working_directory: plan::WorkingDirectory,
}

impl ModelSelectionRuntime {
    /// Bind deployment-authorized registration and working-directory pins.
    ///
    /// The caller must already have authorized the registered implementation,
    /// settings and empty parameter contracts and working directory (checkout plus filesystem
    /// contract). This constructor only rejects empty or malformed pins; it
    /// does not establish deployment or checkout authority.
    pub fn new(
        implementation: agent::AgentImplementation,
        settings_contract: agent::ConfigurationContractRef,
        parameters_contract: agent::ConfigurationContractRef,
        working_directory: plan::WorkingDirectory,
    ) -> Result<Self, PlanError> {
        match implementation
            .implementation
            .as_ref()
            .ok_or(PlanError::UnsupportedRuntime)?
        {
            agent::agent_implementation::Implementation::RegisteredExtension(version) => {
                shape::bounded(&version.extension_id, 128)?;
                shape::bounded(&version.version, 128)?;
            }
            agent::agent_implementation::Implementation::PlatformHarness(_) => {
                return Err(PlanError::UnsupportedRuntime);
            }
        }
        let digest = implementation
            .definition_digest
            .as_option()
            .ok_or(PlanError::InvalidPlan)?;
        shape::digest(&digest.algorithm, &digest.value)?;
        shape::contract(&settings_contract)?;
        if settings_contract.message_type != agent::ModelSelection::FULL_NAME {
            return Err(PlanError::UnsupportedRuntime);
        }
        shape::contract(&parameters_contract)?;
        if parameters_contract.message_type != "google.protobuf.Empty" {
            return Err(PlanError::UnsupportedRuntime);
        }
        shape::working_directory(&working_directory)?;
        if working_directory.checkout.revision.as_deref().is_none_or(str::is_empty) {
            return Err(PlanError::InvalidPlan);
        }
        Ok(Self {
            implementation,
            settings_contract,
            parameters_contract,
            working_directory,
        })
    }

    pub fn working_directory(&self) -> &plan::WorkingDirectory {
        &self.working_directory
    }
}

impl RuntimePlanInterpreter for ModelSelectionRuntime {
    fn implementation(&self) -> &agent::AgentImplementation {
        &self.implementation
    }

    fn settings_contract(&self) -> &agent::ConfigurationContractRef {
        &self.settings_contract
    }

    fn settings_type_url(&self) -> &str {
        agent::ModelSelection::TYPE_URL
    }

    fn execution_contract(&self) -> &agent::ConfigurationContractRef {
        &self.settings_contract
    }

    fn validate_and_project(
        &self,
        original: &agent::AgentConfiguration,
        plan: &plan::SessionExecutionPlan,
    ) -> Result<agent::NativeConfiguration, PlanError> {
        // Candidate, work, compaction, registration and settings-byte joins are
        // enforced by source::verify_runtime before this projection runs.
        if plan.working_directory.as_option() != Some(&self.working_directory) {
            return Err(PlanError::OriginalSourceMismatch);
        }
        if !matches!(&plan.model_access.profile, Some(plan::model_access_profile::Profile::Managed(m)) if m.auxiliary.is_empty())
            || !plan.dependencies.is_empty()
            || plan.candidate.is_set()
            || plan.work.is_set()
        {
            return Err(PlanError::UnsupportedRuntime);
        }
        if let Some(dependencies) = original.dependencies.as_option()
            && (!dependencies.skills.is_empty()
                || !dependencies.tools.is_empty()
                || !dependencies.memories.is_empty()
                || !dependencies.connections.is_empty()
                || !dependencies.delegates.is_empty())
        {
            return Err(PlanError::UnsupportedRuntime);
        }
        if original
            .variables_schema
            .as_option()
            .is_some_and(|schema| !schema.variables.is_empty())
        {
            return Err(PlanError::UnsupportedRuntime);
        }
        let bindings = plan.variables.as_option().ok_or(PlanError::Variables)?;
        let values = bindings.values.as_option().ok_or(PlanError::Variables)?;
        if !values.fields.is_empty() {
            return Err(PlanError::Variables);
        }
        let settings = original.settings.as_option().ok_or(PlanError::OriginalSourceMismatch)?;
        if settings.type_url != agent::ModelSelection::TYPE_URL {
            return Err(PlanError::UnsupportedRuntime);
        }
        let bytes = settings.value.as_ref();
        let selection = super::primary::decode_selection(bytes)?;
        let parameters = selection.parameters.as_option().ok_or(PlanError::InvalidPlan)?;
        shape::native(parameters)?;
        if parameters.contract.as_option() != Some(&self.parameters_contract)
            || !parameters.configuration_bytes.is_empty()
        {
            return Err(PlanError::UnsupportedRuntime);
        }
        Ok(agent::NativeConfiguration {
            contract: self.settings_contract.clone().into(),
            configuration_bytes: bytes.to_vec(),
            configuration_digest: agent::Digest {
                algorithm: "sha256".into(),
                value: Sha256::digest(bytes).to_vec(),
            }
            .into(),
        })
    }
}
