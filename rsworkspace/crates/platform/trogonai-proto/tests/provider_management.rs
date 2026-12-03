#![cfg(feature = "model-access")]

use buffa::{HasMessageView, Message, MessageField, MessageView, ViewEncode};
use trogonai_proto::agents::agents::v1alpha1::Digest;
use trogonai_proto::connections::types::v1alpha1::{
    ConnectionId, ConnectionRef, ConnectorId, ConnectorReleaseId, ConnectorReleaseParent, ConnectorReleaseRef,
    Digest as ConnectionDigest, ProjectResourceParent,
};
use trogonai_proto::model_access::provider_management::v1alpha1::{
    BearerCredentialPresentation, CredentialPresentation, ManagedOAuth2Authentication,
    ProviderAuthenticationSpecification, ProviderConfigurationArtifact, ProviderConfigurationFeatureId,
    ProviderConfigurationSpecification, credential_presentation::Presentation,
    provider_authentication_specification::Method,
};
use trogonai_proto::projects::projects::v1alpha1::ProjectId;

const BASELINE_FEATURE: &str = "provider_management.specification.v1";
const CURRENT_CONFIGURATION: &[u8] = b"\x0a\x01\x31\x62\x26\x0a\x24provider_management.specification.v1";
const CURRENT_DIGEST: &[u8] = &[
    0xb1, 0x2d, 0x96, 0x67, 0x94, 0x8c, 0xdc, 0xd7, 0xe3, 0xde, 0xa9, 0x6a, 0x79, 0xc7, 0xdf, 0x13, 0x55, 0x7f, 0x9b,
    0xd8, 0xdf, 0xdd, 0x38, 0x7f, 0x16, 0xa1, 0xdc, 0x8b, 0x04, 0xa1, 0xc5, 0xaa,
];
const FUTURE_CONFIGURATION: &[u8] = b"\x0a\x0efuture-version\x62\x18\x0a\x16example.future-feature\xf8\x07\x01";
const FUTURE_DIGEST: &[u8] = &[
    0x5f, 0x92, 0x89, 0x68, 0x9f, 0xda, 0xf3, 0x38, 0xda, 0xef, 0x04, 0x93, 0xc1, 0x8c, 0xe6, 0xb5, 0x6b, 0x6d, 0x29,
    0xc8, 0x67, 0xc9, 0xfe, 0xa9, 0x83, 0x46, 0xa4, 0x77, 0xdf, 0x5b, 0x18, 0xa9,
];

fn artifact(version: &str, payload: &[u8], digest: &[u8], feature: &str) -> ProviderConfigurationArtifact {
    ProviderConfigurationArtifact {
        specification_version: version.to_owned(),
        configuration_bytes: payload.to_vec(),
        configuration_digest: MessageField::some(Digest {
            algorithm: "sha256".to_owned(),
            value: digest.to_vec(),
        }),
        required_features: vec![ProviderConfigurationFeatureId {
            value: feature.to_owned(),
        }],
    }
}

#[test]
fn version_one_artifact_matches_the_shared_typescript_and_contract_fixture() -> Result<(), Box<dyn std::error::Error>> {
    let specification: ProviderConfigurationSpecification = serde_json::from_value(serde_json::json!({
        "contractVersion": "1",
        "requiredFeatures": [{"value": BASELINE_FEATURE}]
    }))?;
    assert_eq!(specification.try_encode_to_vec()?, CURRENT_CONFIGURATION);

    let original = artifact("1", CURRENT_CONFIGURATION, CURRENT_DIGEST, BASELINE_FEATURE);
    let expected_wire = [
        b"\x0a\x01\x31\x12\x2b".as_slice(),
        CURRENT_CONFIGURATION,
        b"\x1a\x2a\x0a\x06sha256\x12\x20",
        CURRENT_DIGEST,
        b"\x22\x26\x0a\x24provider_management.specification.v1",
    ]
    .concat();
    let wire = original.try_encode_to_vec()?;
    assert_eq!(wire, expected_wire);

    let decoded = ProviderConfigurationArtifact::decode_from_slice(&wire)?;
    assert_eq!(decoded.configuration_bytes, CURRENT_CONFIGURATION);
    assert_eq!(decoded.configuration_digest.value.as_slice(), CURRENT_DIGEST);
    assert_eq!(decoded.required_features, specification.required_features);
    assert_eq!(decoded.try_encode_to_vec()?, wire);
    Ok(())
}

#[test]
fn opaque_artifact_relays_future_payload_bytes_that_the_typed_decoder_discards()
-> Result<(), Box<dyn std::error::Error>> {
    let decoded_payload = ProviderConfigurationSpecification::decode_from_slice(FUTURE_CONFIGURATION)?;
    assert_eq!(decoded_payload.contract_version, "future-version");
    assert_ne!(decoded_payload.try_encode_to_vec()?, FUTURE_CONFIGURATION);

    let original = artifact(
        "future-version",
        FUTURE_CONFIGURATION,
        FUTURE_DIGEST,
        "example.future-feature",
    );
    let wire = original.try_encode_to_vec()?;
    let relayed = ProviderConfigurationArtifact::decode_from_slice(&wire)?;
    assert_eq!(relayed.configuration_bytes, FUTURE_CONFIGURATION);
    assert_eq!(relayed.configuration_digest.value.as_slice(), FUTURE_DIGEST);
    assert_eq!(relayed.required_features, original.required_features);
    assert_eq!(relayed.try_encode_to_vec()?, wire);

    let view = ProviderConfigurationArtifact::decode_view(&wire)?;
    assert_eq!(view.to_owned_message()?, original);
    assert_eq!(view.try_encode_to_vec()?, wire);
    Ok(())
}

#[test]
fn empty_list_presence_survives_alongside_selected_discovery() -> Result<(), Box<dyn std::error::Error>> {
    let absent: ProviderConfigurationSpecification = serde_json::from_value(serde_json::json!({
        "contractVersion": "1",
        "modelSelection": {}
    }))?;
    let empty: ProviderConfigurationSpecification = serde_json::from_value(serde_json::json!({
        "contractVersion": "1",
        "modelSelection": {
            "listedModels": {"models": []},
            "discovery": {"mode": "PROVIDER_DISCOVERY_MODE_SELECTED", "rules": []}
        }
    }))?;
    let absent_wire = absent.try_encode_to_vec()?;
    let empty_wire = empty.try_encode_to_vec()?;
    assert_ne!(absent_wire, empty_wire);

    let absent_roundtrip = ProviderConfigurationSpecification::decode_from_slice(&absent_wire)?;
    let empty_roundtrip = ProviderConfigurationSpecification::decode_from_slice(&empty_wire)?;
    assert!(absent_roundtrip.model_selection.is_set());
    assert!(!absent_roundtrip.model_selection.listed_models.is_set());
    assert!(empty_roundtrip.model_selection.listed_models.is_set());
    assert!(empty_roundtrip.model_selection.listed_models.models.is_empty());
    assert!(empty_roundtrip.model_selection.discovery.is_set());
    assert_eq!(
        serde_json::to_value(&empty_roundtrip)?["modelSelection"]["discovery"]["mode"],
        "PROVIDER_DISCOVERY_MODE_SELECTED"
    );
    assert_eq!(empty_roundtrip.try_encode_to_vec()?, empty_wire);
    Ok(())
}

#[test]
fn ordered_model_overrides_keep_an_explicitly_empty_replacement() -> Result<(), Box<dyn std::error::Error>> {
    let original: ProviderConfigurationSpecification = serde_json::from_value(serde_json::json!({
        "contractVersion": "1",
        "modelSelection": {
            "listedModels": {"models": [{"value": "namespace/Model:Alias"}]},
            "discovery": {"mode": "PROVIDER_DISCOVERY_MODE_SELECTED"}
        },
        "compatibility": {
            "defaultFormats": {"formats": ["PROVIDER_API_FORMAT_OPENAI_CHAT_COMPLETIONS"]},
            "modelOverrides": [
                {"match": {"pattern": "namespace/Model:*"}, "replacementFormats": {}},
                {"match": {"pattern": "*"}, "replacementFormats": {"formats": ["PROVIDER_API_FORMAT_OPENAI_DECISIONS"]}}
            ]
        }
    }))?;
    let wire = original.try_encode_to_vec()?;
    let decoded = ProviderConfigurationSpecification::decode_from_slice(&wire)?;
    assert_eq!(decoded, original);
    assert!(decoded.compatibility.model_overrides[0].replacement_formats.is_set());
    assert!(
        decoded.compatibility.model_overrides[0]
            .replacement_formats
            .formats
            .is_empty()
    );

    let json = serde_json::to_value(&decoded)?;
    assert_eq!(
        json["modelSelection"]["listedModels"]["models"][0]["value"],
        "namespace/Model:Alias"
    );
    assert_eq!(
        json["compatibility"]["modelOverrides"][0]["match"]["pattern"],
        "namespace/Model:*"
    );
    assert_eq!(json["compatibility"]["modelOverrides"][1]["match"]["pattern"], "*");
    assert_eq!(
        json["compatibility"]["modelOverrides"][1]["replacementFormats"]["formats"][0],
        "PROVIDER_API_FORMAT_OPENAI_DECISIONS"
    );
    Ok(())
}

#[test]
fn managed_oauth_drafts_and_typed_connection_references_roundtrip_owned_views_and_json()
-> Result<(), Box<dyn std::error::Error>> {
    let connection_ref = ConnectionRef {
        connection_id: MessageField::some(ConnectionId {
            value: "connection-1".to_owned(),
        }),
        configuration_digest: MessageField::some(ConnectionDigest {
            algorithm: "sha256".to_owned(),
            value: vec![1; 32],
        }),
        connector_release_ref: MessageField::some(ConnectorReleaseRef {
            release_id: MessageField::some(ConnectorReleaseId {
                value: "release-1".to_owned(),
            }),
            definition_digest: MessageField::some(ConnectionDigest {
                algorithm: "sha256".to_owned(),
                value: vec![2; 32],
            }),
            resource_parent: MessageField::some(ConnectorReleaseParent {
                connector_id: MessageField::some(ConnectorId {
                    value: "example-connector".to_owned(),
                }),
            }),
        }),
        resource_parent: MessageField::some(ProjectResourceParent {
            project_id: MessageField::some(ProjectId {
                value: "custody-project".to_owned(),
            }),
        }),
    };

    for selected_ref in [None, Some(connection_ref)] {
        let authentication = ManagedOAuth2Authentication {
            connection_ref: selected_ref.clone().map_or_else(MessageField::none, MessageField::some),
            presentation: MessageField::some(CredentialPresentation {
                presentation: Some(Presentation::BearerToken(Box::new(BearerCredentialPresentation {}))),
            }),
        };
        let original = ProviderConfigurationSpecification {
            contract_version: "1".to_owned(),
            authentication: MessageField::some(ProviderAuthenticationSpecification {
                method: Some(Method::ManagedOauth2(Box::new(authentication))),
            }),
            required_features: vec![
                ProviderConfigurationFeatureId {
                    value: BASELINE_FEATURE.to_owned(),
                },
                ProviderConfigurationFeatureId {
                    value: "provider_management.authentication.managed_oauth2.v1".to_owned(),
                },
            ],
            ..Default::default()
        };

        let wire = original.try_encode_to_vec()?;
        let owned = ProviderConfigurationSpecification::decode_from_slice(&wire)?;
        assert_eq!(owned, original);
        let view = ProviderConfigurationSpecification::decode_view(&wire)?;
        assert_eq!(view.to_owned_message()?, original);
        assert_eq!(view.try_encode_to_vec()?, wire);

        let json = serde_json::to_value(&owned)?;
        let managed = &json["authentication"]["managedOauth2"];
        assert!(managed.is_object());
        assert_eq!(managed.get("connectionRef").is_some(), selected_ref.is_some());
        if let Some(reference) = selected_ref {
            assert_eq!(managed["connectionRef"], serde_json::to_value(reference)?);
        }
        assert_eq!(managed["presentation"]["bearerToken"], serde_json::json!({}));
        assert!(json["authentication"].get("passthrough").is_none());
        assert!(json["authentication"].get("subscription").is_none());
        let from_json: ProviderConfigurationSpecification = serde_json::from_value(json)?;
        assert_eq!(from_json, original);
        assert_eq!(from_json.try_encode_to_vec()?, wire);
    }
    Ok(())
}
