use super::*;
use trogon_session_plan::{RegisteredPlanInputs, RuntimePlanInterpreter};

struct Extension {
    source: plan::SessionExecutionPlan,
    original: Vec<u8>,
}

impl Extension {
    fn new() -> Self {
        let mut source = valid_plan();
        let original = agent::AgentConfiguration {
            contract_version: 1,
            description: "registered extension".into(),
            runtime: source.implementation.clone(),
            settings: buffa_types::google::protobuf::Any {
                type_url: "type.googleapis.com/google.protobuf.Empty".into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
        .encode_to_vec();
        let reference = agent::AgentConfigurationRef {
            configuration_digest: agent::Digest {
                algorithm: "sha256".into(),
                value: Sha256::digest(&original).to_vec(),
            }
            .into(),
        };
        source.agent_revision.get_or_insert_default().configuration = reference.clone().into();
        source.effective_configuration = reference.into();
        Self { source, original }
    }

    fn inputs(&self) -> RegisteredPlanInputs<'_> {
        RegisteredPlanInputs {
            session_id: "parent-example",
            project_id: "project-example",
            checkout: self.source.working_directory.checkout.as_option().unwrap(),
            revision: self.source.agent_revision.as_option().unwrap(),
            original_configuration: &self.original,
            interpreter: self,
        }
    }
}

impl RuntimePlanInterpreter for Extension {
    fn implementation(&self) -> &agent::AgentImplementation {
        self.source.implementation.as_option().unwrap()
    }
    fn settings_contract(&self) -> &agent::ConfigurationContractRef {
        self.source.runtime_settings.contract.as_option().unwrap()
    }
    fn settings_type_url(&self) -> &str {
        "type.googleapis.com/google.protobuf.Empty"
    }
    fn execution_contract(&self) -> &agent::ConfigurationContractRef {
        self.source.execution_contract.as_option().unwrap()
    }
    fn validate_and_project(
        &self,
        _: &agent::AgentConfiguration,
        _: &plan::SessionExecutionPlan,
    ) -> Result<agent::NativeConfiguration, PlanError> {
        Ok(self.source.effective_runtime_configuration.as_option().unwrap().clone())
    }
}

#[test]
fn admission_checks_independent_inputs_and_retains_preflighted_bytes() {
    let decoder = RegisteredPlanDecoder::new(contract()).unwrap();
    let extension = Extension::new();
    let inputs = extension.inputs();
    let stored = stored_bytes(extension.source.encode_to_vec());
    let admitted = decoder.admit_registered(&stored, inputs).unwrap();
    assert_eq!(admitted.original_bytes(), stored.plan_bytes);

    let mut revision = inputs.revision.clone();
    revision.revision_number += 1;
    let mut checkout = inputs.checkout.clone();
    checkout.uri.push_str("/other");
    for changed in [
        RegisteredPlanInputs {
            session_id: "other",
            ..inputs
        },
        RegisteredPlanInputs {
            project_id: "other",
            ..inputs
        },
        RegisteredPlanInputs {
            revision: &revision,
            ..inputs
        },
        RegisteredPlanInputs {
            checkout: &checkout,
            ..inputs
        },
        RegisteredPlanInputs {
            original_configuration: b"other",
            ..inputs
        },
    ] {
        assert_eq!(
            decoder.admit_registered(&stored, changed).unwrap_err(),
            PlanError::OriginalSourceMismatch
        );
    }
    let mut duplicate = stored.plan_bytes.clone();
    duplicate.extend_from_slice(&[8, 1]);
    assert_eq!(
        decoder.admit_registered(&stored_bytes(duplicate), inputs).unwrap_err(),
        PlanError::Wire
    );
}

#[test]
fn structural_acceptance_cannot_replace_runtime_and_source_admission() {
    let decoder = RegisteredPlanDecoder::new(contract()).unwrap();
    let extension = Extension::new();
    let check = |changed: plan::SessionExecutionPlan, expected| {
        let stored = stored_bytes(changed.encode_to_vec());
        decoder.decode(&stored).unwrap();
        assert_eq!(
            decoder.admit_registered(&stored, extension.inputs()).unwrap_err(),
            expected
        );
    };
    let mut changed = extension.source.clone();
    changed
        .effective_runtime_configuration
        .get_or_insert_default()
        .contract
        .get_or_insert_default()
        .version = "2".into();
    check(changed, PlanError::OriginalSourceMismatch);

    let mut changed = extension.source.clone();
    changed.execution_contract.get_or_insert_default().version = "2".into();
    check(changed, PlanError::UnsupportedRuntime);

    let mut changed = extension.source.clone();
    changed.variables = serde_json::from_value::<agent::VariableBindings>(serde_json::json!({"values":{"extra":true}}))
        .unwrap()
        .into();
    check(changed, PlanError::Variables);

    let mut changed = extension.source.clone();
    changed.model_access.get_or_insert_default().profile =
        Some(plan::model_access_profile::Profile::Managed(Box::default()));
    check(changed, PlanError::UnsupportedRuntime);

    let mut changed = extension.source.clone();
    let pin = agent::ExactDelegateRevisionPin {
        agent_id: "child-agent".into(),
        revision: 1,
        configuration_digest: extension.inputs().revision.configuration.configuration_digest.clone(),
    };
    let delegate = agent::DelegateDeclaration {
        binding_name: "delegate".into(),
        requirement: agent::DependencyRequirement::Required.into(),
        selection: Some(agent::delegate_declaration::Selection::ExactPin(Box::new(pin.clone()))),
    };
    changed.dependencies.push(plan::ResolvedDependency {
        declaring_resource: plan::DependencyDeclarer {
            resource: Some(plan::dependency_declarer::Resource::Agent(Box::new(
                extension.inputs().revision.clone(),
            ))),
        }
        .into(),
        binding_name: Some("delegate".into()),
        declaration: Some(plan::resolved_dependency::Declaration::DelegateDeclaration(Box::new(
            delegate,
        ))),
        resolution: Some(plan::resolved_dependency::Resolution::Delegate(Box::new(pin))),
    });
    check(changed, PlanError::UnsupportedRuntime);

    let mut changed = extension.source.clone();
    changed.candidate = serde_json::from_value::<session::CandidateRef>(serde_json::json!({
        "candidateId":{"value":"candidate-example"}, "contentDigest":support::digest(b"candidate")
    }))
    .unwrap()
    .into();
    check(changed, PlanError::OriginalSourceMismatch);
}
