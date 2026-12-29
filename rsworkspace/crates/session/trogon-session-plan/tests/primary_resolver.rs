#![allow(clippy::expect_used, clippy::unwrap_used)]

#[allow(dead_code)]
mod support;

use buffa::{Message as _, MessageName};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use trogon_session_plan::{
    ManagedPrimaryModelResolver, ManagedPrimaryResolver, PlanError,
    wire::{agent, plan},
};
use trogonai_proto::session_contracts::trogonai::model_access::provider_connections::v1alpha1::ProviderProtocol;

fn digest(bytes: &[u8]) -> agent::Digest {
    agent::Digest {
        algorithm: "sha256".into(),
        value: Sha256::digest(bytes).to_vec(),
    }
}

fn revision() -> agent::AgentRevisionRef {
    agent::AgentRevisionRef {
        agent_id: "agent-example".into(),
        revision_number: 1,
        configuration: agent::AgentConfigurationRef {
            configuration_digest: digest(b"original-configuration").into(),
        }
        .into(),
    }
}

fn selection_and_route() -> (agent::ModelSelection, plan::ResolvedModelRoute) {
    let pin = json!({
        "versionRef":{"modelId":"catalog-model", "version":"1"},
        "definitionDigest":support::digest(b"model")
    });
    let mut selection = pin.clone();
    selection["parameters"] = json!({
        "contract":{"messageType":"google.protobuf.Empty", "version":"1", "definitionDigest":support::digest(b"params")},
        "configurationBytes":"", "configurationDigest":support::digest(b"")
    });
    let selection: agent::ModelSelection = serde_json::from_value(selection).unwrap();
    let route: plan::ResolvedModelRoute = serde_json::from_value(json!({
        "contractVersion":1,
        "contract":{"messageType":plan::ResolvedModelRoute::FULL_NAME, "version":"1", "definitionDigest":support::digest(b"route")},
        "modelSelectionDigest":support::digest(&selection.encode_to_vec()),
        "providerModel":{"value":"gpt-4.1-2025-04-14"},
        "protocol":ProviderProtocol::OpenaiResponses,
        "driver":{
            "driverId":"responses", "version":"1", "definitionDigest":support::digest(b"driver"),
            "translationContract":{"messageType":"example.Translation", "version":"1", "definitionDigest":support::digest(b"translation")}
        },
        "connectionId":{"value":"approved-connection"},
        "connectionConfigurationDigest":support::digest(b"connection"),
        "credentialBindingId":{"value":"approved-binding"},
        "credentialConfigurationDigest":support::digest(b"binding"),
        "catalogPin":pin
    }))
    .unwrap();
    (selection, route)
}

fn agent_configuration(selection: &agent::ModelSelection) -> agent::AgentConfiguration {
    agent::AgentConfiguration {
        runtime: support::valid_plan().implementation.clone(),
        settings: buffa_types::google::protobuf::Any {
            type_url: agent::ModelSelection::TYPE_URL.into(),
            value: selection.encode_to_vec().into(),
            ..Default::default()
        }
        .into(),
        contract_version: 1,
        description: "primary resolver fixture".into(),
        ..Default::default()
    }
}

fn resolver() -> (ManagedPrimaryResolver, agent::ModelSelection, agent::AgentConfiguration) {
    let (selection, route) = selection_and_route();
    let configuration = agent_configuration(&selection);
    let resolver = ManagedPrimaryResolver::new("project-example", revision(), route).unwrap();
    (resolver, selection, configuration)
}

#[test]
fn resolves_selection_from_original_settings_only() {
    let (resolver, selection, configuration) = resolver();
    let primary = resolver
        .resolve_primary(&configuration, resolver.revision(), resolver.project_id())
        .unwrap();
    assert_eq!(primary.selection.as_option(), Some(&selection));
    assert_eq!(primary.route.as_option(), Some(resolver.route()));
}

#[test]
fn rejects_revision_or_project_mismatch() {
    let (resolver, _, configuration) = resolver();
    let mut other_revision = revision();
    other_revision.agent_id = "other-agent".into();
    assert_eq!(
        resolver
            .resolve_primary(&configuration, &other_revision, resolver.project_id())
            .err(),
        Some(PlanError::OriginalSourceMismatch)
    );
    assert_eq!(
        resolver
            .resolve_primary(&configuration, resolver.revision(), "other-project")
            .err(),
        Some(PlanError::OriginalSourceMismatch)
    );
}

#[test]
fn requires_exact_model_selection_type_url() {
    let (resolver, _, mut configuration) = resolver();
    configuration.settings.get_or_insert_default().type_url = "type.googleapis.com/google.protobuf.Empty".into();
    assert_eq!(
        resolver
            .resolve_primary(&configuration, resolver.revision(), resolver.project_id())
            .err(),
        Some(PlanError::UnsupportedRuntime)
    );
}

#[test]
fn requires_settings_bytes_digest() {
    let (resolver, _, mut configuration) = resolver();
    let settings = configuration.settings.get_or_insert_default();
    let mut bytes = settings.value.as_ref().to_vec();
    bytes.push(0);
    settings.value = bytes.into();
    assert_eq!(
        resolver
            .resolve_primary(&configuration, resolver.revision(), resolver.project_id())
            .err(),
        Some(PlanError::DigestMismatch)
    );
}

#[test]
fn requires_catalog_pin_version_and_definition() {
    let (selection, mut route) = selection_and_route();
    route
        .catalog_pin
        .get_or_insert_default()
        .version_ref
        .get_or_insert_default()
        .model_id = "other-model".into();
    let resolver = ManagedPrimaryResolver::new("project-example", revision(), route).unwrap();
    let configuration = agent_configuration(&selection);
    assert_eq!(
        resolver
            .resolve_primary(&configuration, resolver.revision(), resolver.project_id())
            .err(),
        Some(PlanError::InvalidPlan)
    );
}

#[test]
fn rejects_ambiguous_settings_bytes() {
    let (selection, mut route) = selection_and_route();
    let original = selection.encode_to_vec();

    let mut with_unknown = original.clone();
    with_unknown.extend_from_slice(&[0xf8, 0x7f, 1]);
    route.model_selection_digest = digest(&with_unknown).into();
    let resolver = ManagedPrimaryResolver::new("project-example", revision(), route.clone()).unwrap();
    let mut configuration = agent_configuration(&selection);
    configuration.settings.get_or_insert_default().value = with_unknown.into();
    assert_eq!(
        resolver
            .resolve_primary(&configuration, resolver.revision(), resolver.project_id())
            .err(),
        Some(PlanError::Wire)
    );

    let mut duplicated = original;
    let length = 1 + 1 + usize::from(duplicated[1]);
    duplicated.extend_from_within(..length.min(duplicated.len()));
    route.model_selection_digest = digest(&duplicated).into();
    let resolver = ManagedPrimaryResolver::new("project-example", revision(), route).unwrap();
    let mut configuration = agent_configuration(&selection);
    configuration.settings.get_or_insert_default().value = duplicated.into();
    assert_eq!(
        resolver
            .resolve_primary(&configuration, resolver.revision(), resolver.project_id())
            .err(),
        Some(PlanError::Wire)
    );
}
