#![allow(clippy::expect_used, clippy::unwrap_used)]

#[allow(dead_code)]
mod support;

use buffa::{Message as _, MessageName};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use trogon_session_plan::{
    ModelSelectionRuntime, PlanError, RuntimePlanInterpreter,
    wire::{agent, plan},
};

fn digest(bytes: &[u8]) -> agent::Digest {
    agent::Digest {
        algorithm: "sha256".into(),
        value: Sha256::digest(bytes).to_vec(),
    }
}

fn settings_contract() -> agent::ConfigurationContractRef {
    agent::ConfigurationContractRef {
        message_type: agent::ModelSelection::FULL_NAME.into(),
        version: "1".into(),
        definition_digest: digest(b"model-selection-contract").into(),
    }
}

fn implementation() -> agent::AgentImplementation {
    serde_json::from_value(json!({
        "registeredExtension":{"extensionId":"example-runtime", "version":"1"},
        "definitionDigest":support::digest(b"runtime-definition")
    }))
    .unwrap()
}

fn working_directory() -> plan::WorkingDirectory {
    support::valid_plan().working_directory.as_option().unwrap().clone()
}

fn selection() -> agent::ModelSelection {
    let pin = json!({
        "versionRef":{"modelId":"catalog-model", "version":"1"},
        "definitionDigest":support::digest(b"model")
    });
    let mut selection = pin;
    selection["parameters"] = json!({
        "contract":{"messageType":"google.protobuf.Empty", "version":"1", "definitionDigest":support::digest(b"params")},
        "configurationBytes":"", "configurationDigest":support::digest(b"")
    });
    serde_json::from_value(selection).unwrap()
}

fn parameters_contract() -> agent::ConfigurationContractRef {
    selection().parameters.contract.as_option().unwrap().clone()
}

fn runtime() -> ModelSelectionRuntime {
    ModelSelectionRuntime::new(
        implementation(),
        settings_contract(),
        parameters_contract(),
        working_directory(),
    )
    .unwrap()
}

fn configuration(selection: &agent::ModelSelection) -> agent::AgentConfiguration {
    agent::AgentConfiguration {
        runtime: implementation().into(),
        settings: buffa_types::google::protobuf::Any {
            type_url: agent::ModelSelection::TYPE_URL.into(),
            value: selection.encode_to_vec().into(),
            ..Default::default()
        }
        .into(),
        contract_version: 1,
        description: "model selection runtime fixture".into(),
        ..Default::default()
    }
}

fn plan_for(selection: &agent::ModelSelection, runtime: &ModelSelectionRuntime) -> plan::SessionExecutionPlan {
    let bytes = selection.encode_to_vec();
    let settings = agent::NativeConfiguration {
        contract: runtime.settings_contract().clone().into(),
        configuration_bytes: bytes.clone(),
        configuration_digest: digest(&bytes).into(),
    };
    let mut plan = support::valid_plan();
    plan.implementation = runtime.implementation().clone().into();
    plan.runtime_settings = settings.clone().into();
    plan.effective_runtime_configuration = settings.into();
    plan.execution_contract = runtime.execution_contract().clone().into();
    plan.working_directory = runtime.working_directory().clone().into();
    plan.variables = agent::VariableBindings {
        values: buffa_types::google::protobuf::Struct::default().into(),
    }
    .into();
    plan.model_access.get_or_insert_default().profile = Some(plan::model_access_profile::Profile::Managed(Box::new(
        plan::ManagedModels {
            primary: plan::ResolvedModel {
                selection: selection.clone().into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        },
    )));
    plan.dependencies.clear();
    plan
}

#[test]
fn projects_identity_bytes_from_authenticated_original_only() {
    let runtime = runtime();
    let selection = selection();
    let original = configuration(&selection);
    let mut plan = plan_for(&selection, &runtime);
    // Request-controlled bytes must not become the projected runtime.
    plan.runtime_settings.get_or_insert_default().configuration_bytes = b"tampered-request".to_vec();
    plan.effective_runtime_configuration
        .get_or_insert_default()
        .configuration_bytes = b"tampered-effective".to_vec();

    let projected = runtime.validate_and_project(&original, &plan).unwrap();
    let expected = selection.encode_to_vec();
    assert_eq!(projected.configuration_bytes, expected);
    assert_eq!(
        projected.configuration_digest.as_option().unwrap().value.as_slice(),
        Sha256::digest(&expected).as_slice()
    );
    assert_eq!(projected.contract.as_option(), Some(runtime.settings_contract()));
    assert_eq!(runtime.settings_type_url(), agent::ModelSelection::TYPE_URL);
    assert_eq!(runtime.execution_contract(), runtime.settings_contract());
}

#[test]
fn requires_exact_authorized_working_directory() {
    let runtime = runtime();
    let selection = selection();
    let original = configuration(&selection);
    let mut plan = plan_for(&selection, &runtime);
    plan.working_directory
        .get_or_insert_default()
        .checkout
        .get_or_insert_default()
        .checkout_id = "other-checkout".into();
    assert_eq!(
        runtime.validate_and_project(&original, &plan).err(),
        Some(PlanError::OriginalSourceMismatch)
    );
}

#[test]
fn refuses_dependencies_and_non_empty_variables() {
    let runtime = runtime();
    let selection = selection();
    let mut original = configuration(&selection);
    let plan = plan_for(&selection, &runtime);

    original.dependencies = agent::AgentDependencies {
        delegates: vec![agent::DelegateDeclaration {
            binding_name: "worker".into(),
            ..Default::default()
        }],
        ..Default::default()
    }
    .into();
    assert_eq!(
        runtime.validate_and_project(&original, &plan).err(),
        Some(PlanError::UnsupportedRuntime)
    );

    let original = configuration(&selection);
    let mut plan = plan_for(&selection, &runtime);
    plan.dependencies.push(plan::ResolvedDependency::default());
    assert_eq!(
        runtime.validate_and_project(&original, &plan).err(),
        Some(PlanError::UnsupportedRuntime)
    );

    let mut plan = plan_for(&selection, &runtime);
    plan.variables
        .get_or_insert_default()
        .values
        .get_or_insert_default()
        .fields
        .insert(
            "name".into(),
            buffa_types::google::protobuf::Value {
                kind: Some(buffa_types::google::protobuf::value::Kind::StringValue("x".into())),
                ..Default::default()
            },
        );
    assert_eq!(
        runtime.validate_and_project(&original, &plan).err(),
        Some(PlanError::Variables)
    );
}

#[test]
fn construction_requires_registered_implementation_and_model_selection_contract() {
    let mut harness = implementation();
    harness.implementation = Some(agent::PlatformHarnessVersionRef { version: "1".into() }.into());
    assert_eq!(
        ModelSelectionRuntime::new(harness, settings_contract(), parameters_contract(), working_directory()).err(),
        Some(PlanError::UnsupportedRuntime)
    );

    let mut contract = settings_contract();
    contract.message_type = "google.protobuf.Empty".into();
    assert_eq!(
        ModelSelectionRuntime::new(implementation(), contract, parameters_contract(), working_directory()).err(),
        Some(PlanError::UnsupportedRuntime)
    );

    let mut directory = working_directory();
    directory.filesystem_contract = Default::default();
    assert_eq!(
        ModelSelectionRuntime::new(implementation(), settings_contract(), parameters_contract(), directory).err(),
        Some(PlanError::InvalidPlan)
    );
}

#[test]
fn refuses_wrong_settings_type_url() {
    let runtime = runtime();
    let selection = selection();
    let mut original = configuration(&selection);
    original.settings.get_or_insert_default().type_url = "type.googleapis.com/google.protobuf.Empty".into();
    let plan = plan_for(&selection, &runtime);
    assert_eq!(
        runtime.validate_and_project(&original, &plan).err(),
        Some(PlanError::UnsupportedRuntime)
    );
}

#[test]
fn rejects_unmanaged_access_and_unregistered_parameters() {
    let runtime = runtime();
    let mut selection = selection();
    let mut plan = plan_for(&selection, &runtime);
    plan.model_access = support::valid_plan().model_access;
    assert!(matches!(
        runtime.validate_and_project(&configuration(&selection), &plan),
        Err(PlanError::UnsupportedRuntime)
    ));
    let parameters = selection.parameters.get_or_insert_default();
    parameters.contract.get_or_insert_default().definition_digest = digest(b"another").into();
    assert!(matches!(
        runtime.validate_and_project(&configuration(&selection), &plan_for(&selection, &runtime)),
        Err(PlanError::UnsupportedRuntime)
    ));
    let parameters = selection.parameters.get_or_insert_default();
    parameters.contract = parameters_contract().into();
    parameters.configuration_bytes = vec![8, 1];
    parameters.configuration_digest = digest(&parameters.configuration_bytes).into();
    assert!(matches!(
        runtime.validate_and_project(&configuration(&selection), &plan_for(&selection, &runtime)),
        Err(PlanError::UnsupportedRuntime)
    ));
}
