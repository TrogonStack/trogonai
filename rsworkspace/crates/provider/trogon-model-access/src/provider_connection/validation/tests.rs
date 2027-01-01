use buffa::{EnumValue, Message, MessageField};
use nkeys::KeyPair;
use trogon_decider::Evolve;
use trogon_decider_testing::evaluate_decision;
use trogon_nats::test_support::JetStreamTestServer;

use super::ProviderValidationReceiptError as Error;
use super::*;
use crate::provider_connection::commands::ActivateProviderConnection;
use crate::provider_connection::tests::{activated_event, registered_event, registration, revoked_event};
use v1alpha1::ProviderProtocol as Protocol;

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn state_with_subject(subject: Option<&str>) -> (v1alpha1::ProviderConnectionRegistration, ProviderConnectionState) {
    let mut registration = registration();
    let mut configuration = registration.configuration.as_option().unwrap().clone();
    configuration.supported_protocols = vec![EnumValue::from(v1alpha1::ProviderProtocol::OpenaiResponses)];
    configuration.provider_subject = subject.map_or_else(MessageField::none, |value| {
        MessageField::some(v1alpha1::ProviderSubjectFingerprint { value: value.into() })
    });
    registration.configuration_bytes = configuration.encode_to_vec();
    registration.configuration_digest = MessageField::some(Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256Digest::of(&registration.configuration_bytes).as_bytes().to_vec(),
    });
    registration.configuration = MessageField::some(configuration);
    let state = ProviderConnectionState::default()
        .evolve(&registered_event(&registration))
        .unwrap();
    (registration, state)
}

fn anthropic_registration(
    authorization: v1alpha1::AuthorizationScheme,
    base_url: &str,
    protocol: v1alpha1::ProviderProtocol,
) -> v1alpha1::ProviderConnectionRegistration {
    let mut registration = registration();
    let mut configuration = registration.configuration.take().unwrap();
    configuration.provider = MessageField::some(v1alpha1::ProviderId {
        value: "anthropic".to_owned(),
    });
    configuration.endpoint = MessageField::some(v1alpha1::ProviderEndpoint {
        endpoint: Some(v1alpha1::provider_endpoint::Endpoint::Network(Box::new(
            v1alpha1::NetworkEndpoint {
                base_url: base_url.to_owned(),
            },
        ))),
    });
    configuration.allowed_models[0].identifier.get_or_insert_default().value = "claude-sonnet-4-6".to_owned();
    configuration.allowed_models[0]
        .catalog_pin
        .get_or_insert_default()
        .version_ref
        .get_or_insert_default()
        .model_id = "claude-sonnet".to_owned();
    configuration.supported_protocols = vec![EnumValue::from(protocol)];
    configuration.provider_subject = MessageField::none();
    registration.configuration_bytes = configuration.encode_to_vec();
    registration.configuration_digest = MessageField::some(Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256Digest::of(&registration.configuration_bytes).as_bytes().to_vec(),
    });
    registration.configuration = MessageField::some(configuration);

    let mut binding = registration.initial_binding.take().unwrap();
    let mut binding_configuration = binding.configuration.take().unwrap();
    let v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(authentication) =
        binding_configuration.authentication.as_mut().unwrap()
    else {
        panic!("fixture must use a stored API key");
    };
    authentication.authorization = EnumValue::from(authorization);
    binding.configuration_bytes = binding_configuration.encode_to_vec();
    binding.configuration_digest = MessageField::some(Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256Digest::of(&binding.configuration_bytes).as_bytes().to_vec(),
    });
    binding.configuration = MessageField::some(binding_configuration);
    registration.initial_binding = MessageField::some(binding);
    registration
}

fn google_registration(
    authorization: v1alpha1::AuthorizationScheme,
    base_url: &str,
    protocol: v1alpha1::ProviderProtocol,
    model: &str,
) -> v1alpha1::ProviderConnectionRegistration {
    let mut registration = registration();
    let mut configuration = registration.configuration.take().unwrap();
    configuration.provider = MessageField::some(v1alpha1::ProviderId {
        value: if protocol == v1alpha1::ProviderProtocol::GeminiGenerateContent {
            "google-gemini"
        } else {
            "google"
        }
        .to_owned(),
    });
    configuration.endpoint = MessageField::some(v1alpha1::ProviderEndpoint {
        endpoint: Some(v1alpha1::provider_endpoint::Endpoint::Network(Box::new(
            v1alpha1::NetworkEndpoint {
                base_url: base_url.to_owned(),
            },
        ))),
    });
    configuration.allowed_models[0].identifier.get_or_insert_default().value = model.to_owned();
    configuration.allowed_models[0]
        .catalog_pin
        .get_or_insert_default()
        .version_ref
        .get_or_insert_default()
        .model_id = model.to_owned();
    configuration.supported_protocols = vec![EnumValue::from(protocol)];
    configuration.provider_subject = MessageField::none();
    registration.configuration_bytes = configuration.encode_to_vec();
    registration.configuration_digest = MessageField::some(Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256Digest::of(&registration.configuration_bytes).as_bytes().to_vec(),
    });
    registration.configuration = MessageField::some(configuration);

    let mut binding = registration.initial_binding.take().unwrap();
    let mut binding_configuration = binding.configuration.take().unwrap();
    let v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(authentication) =
        binding_configuration.authentication.as_mut().unwrap()
    else {
        panic!("fixture must use a stored API key");
    };
    authentication.authorization = EnumValue::from(authorization);
    binding.configuration_bytes = binding_configuration.encode_to_vec();
    binding.configuration_digest = MessageField::some(Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256Digest::of(&binding.configuration_bytes).as_bytes().to_vec(),
    });
    binding.configuration = MessageField::some(binding_configuration);
    registration.initial_binding = MessageField::some(binding);
    registration
}

fn anthropic_record_for(
    tenant: &TenantAccount,
    registration: &v1alpha1::ProviderConnectionRegistration,
    revision: StreamPosition,
    issued_at: u64,
) -> ReceiptRecord {
    let mut record = record_for(tenant, registration, revision, issued_at);
    record.kind = ValidationKind::AnthropicMessagesXApiKeyActivationV2;
    record.credential_pin = Some(CredentialPinRecord {
        version: 1,
        credential_sha256: hex::encode(Sha256Digest::of(b"fixture").as_bytes()),
    });
    record
}

fn record_for(
    tenant: &TenantAccount,
    registration: &v1alpha1::ProviderConnectionRegistration,
    revision: StreamPosition,
    issued_at: u64,
) -> ReceiptRecord {
    let binding = registration.initial_binding.as_option().unwrap();
    let configuration = registration.configuration.as_option().unwrap();
    let v1alpha1::provider_endpoint::Endpoint::Network(endpoint) =
        configuration.endpoint.as_option().unwrap().endpoint.as_ref().unwrap()
    else {
        panic!("expected a network endpoint");
    };
    let offering = &configuration.allowed_models[0];
    let catalog_pin = offering.catalog_pin.as_option().unwrap();
    let definition = catalog_pin.definition_digest.as_option().unwrap();
    let version = catalog_pin.version_ref.as_option().unwrap();
    ReceiptRecord {
        kind: ValidationKind::OpenaiResponsesBearerActivationV1,
        command_id: None,
        tenant: tenant.as_str().to_owned(),
        revision: revision.as_u64(),
        connection_id: registration.id.as_option().unwrap().value.clone(),
        binding_id: binding.id.as_option().unwrap().value.clone(),
        configuration_sha256: hex::encode(registration.configuration_digest.as_option().unwrap().value.as_slice()),
        binding_configuration_sha256: hex::encode(binding.configuration_digest.as_option().unwrap().value.as_slice()),
        base_url: endpoint.base_url.clone(),
        served_model: offering.identifier.as_option().unwrap().value.clone(),
        provider_revision: offering.provider_revision.clone(),
        catalog_model_id: version.model_id.clone(),
        catalog_version: version.version.clone(),
        catalog_definition_sha256: hex::encode(definition.value.as_slice()),
        provider_subject: configuration
            .provider_subject
            .as_option()
            .map_or(SubjectEvidence::Unavailable, |subject| SubjectEvidence::Fingerprint {
                value: subject.value.clone(),
            }),
        credential_pin: None,
        issued_at,
        expires_at: issued_at + 60,
    }
}

fn encode(record: &ReceiptRecord) -> (Vec<u8>, ProviderValidationId) {
    let bytes = serde_json::to_vec(record).unwrap();
    let id = ProviderValidationId::parse(hex::encode(Sha256Digest::of(&bytes).as_bytes())).unwrap();
    (bytes, id)
}

fn revision(value: u64) -> StreamPosition {
    StreamPosition::try_new(value).unwrap()
}

fn verify_fixture(
    record: &ReceiptRecord,
    tenant: &TenantAccount,
    state: &ProviderConnectionState,
    revision: StreamPosition,
    now: u64,
) -> Result<VerifiedValidationReceipt, ProviderValidationReceiptError> {
    let (bytes, id) = encode(record);
    verify_record(
        &bytes,
        tenant,
        state,
        revision,
        &id,
        UNIX_EPOCH + Duration::from_secs(now),
    )
}

#[test]
fn managed_route_supports_only_declared_driver_pairs() {
    assert!(managed_route_supports_scheme(
        "openai",
        v1alpha1::ProviderProtocol::OpenaiResponses,
        Some(v1alpha1::AuthorizationScheme::BearerToken),
    ));
    assert!(managed_route_supports_scheme(
        "bedrock",
        v1alpha1::ProviderProtocol::BedrockConverse,
        Some(v1alpha1::AuthorizationScheme::BearerToken),
    ));
    assert!(managed_route_supports_scheme(
        "anthropic",
        v1alpha1::ProviderProtocol::AnthropicMessages,
        Some(v1alpha1::AuthorizationScheme::XApiKey),
    ));
    assert!(managed_route_supports_scheme(
        "google-gemini",
        v1alpha1::ProviderProtocol::GeminiGenerateContent,
        Some(v1alpha1::AuthorizationScheme::XGoogApiKey),
    ));
    assert!(!managed_route_supports_scheme(
        "anthropic",
        v1alpha1::ProviderProtocol::AnthropicMessages,
        Some(v1alpha1::AuthorizationScheme::BearerToken),
    ));
    assert!(managed_route_supports_scheme(
        "bedrock",
        v1alpha1::ProviderProtocol::BedrockModelInvoke,
        Some(v1alpha1::AuthorizationScheme::BearerToken),
    ));
    for scheme in [
        None,
        Some(v1alpha1::AuthorizationScheme::XApiKey),
        Some(v1alpha1::AuthorizationScheme::XGoogApiKey),
    ] {
        assert!(!managed_route_supports_scheme(
            "bedrock",
            v1alpha1::ProviderProtocol::BedrockModelInvoke,
            scheme,
        ));
    }

    for scheme in [
        None,
        Some(v1alpha1::AuthorizationScheme::XApiKey),
        Some(v1alpha1::AuthorizationScheme::XGoogApiKey),
        Some(v1alpha1::AuthorizationScheme::HecToken),
        Some(v1alpha1::AuthorizationScheme::CloudflareAiGateway),
    ] {
        assert!(!managed_route_supports_scheme(
            "openai",
            v1alpha1::ProviderProtocol::OpenaiResponses,
            scheme,
        ));
    }

    for (provider, protocol) in [
        ("anthropic", v1alpha1::ProviderProtocol::AnthropicMessages),
        ("google", v1alpha1::ProviderProtocol::GoogleGenerateContent),
        ("google", v1alpha1::ProviderProtocol::GoogleRawPredict),
        ("unknown", v1alpha1::ProviderProtocol::OpenaiResponses),
    ] {
        assert!(!managed_route_supports_scheme(
            provider,
            protocol,
            Some(v1alpha1::AuthorizationScheme::BearerToken),
        ));
    }
}

#[test]
fn an_output_limit_selection_does_not_change_what_a_responses_connection_is_approved_for() {
    for field in [
        v1alpha1::OpenAiOutputLimitField::MaxTokens,
        v1alpha1::OpenAiOutputLimitField::MaxCompletionTokens,
    ] {
        let mut registration = state_with_subject(None).0;
        let mut configuration = registration.configuration.take().unwrap();
        configuration.open_ai_output_limit_field = Some(field.into());
        configuration.allowed_models[0].identifier.get_or_insert_default().value = "gpt-4.1-2025-04-14".to_owned();
        registration.configuration_bytes = configuration.encode_to_vec();
        registration.configuration_digest = MessageField::some(Digest {
            algorithm: "sha256".to_owned(),
            value: Sha256Digest::of(&registration.configuration_bytes).as_bytes().to_vec(),
        });
        registration.configuration = MessageField::some(configuration);
        let state = ProviderConnectionState::default()
            .evolve(&registered_event(&registration))
            .unwrap();
        let route = responses_route(&state, v1alpha1::ProviderConnectionLifecycle::Pending).unwrap();
        let approved = issuer::ApprovedModel::new(
            route.served_model.to_owned(),
            route.catalog_model_id.to_owned(),
            route.catalog_version.to_owned(),
            route.catalog_digest.clone(),
        )
        .unwrap();

        assert!(approved.permits(&route), "{field:?}");
    }
}

#[test]
fn unreviewed_google_protocols_have_no_validation_route() {
    let routed = |registration: &v1alpha1::ProviderConnectionRegistration| {
        let state = ProviderConnectionState::default()
            .evolve(&registered_event(registration))
            .unwrap();
        responses_route(&state, v1alpha1::ProviderConnectionLifecycle::Pending).is_some()
    };

    for protocol in [
        v1alpha1::ProviderProtocol::GoogleGenerateContent,
        v1alpha1::ProviderProtocol::GoogleRawPredict,
    ] {
        for base_url in [
            crate::provider_connection::google::BASE_URL,
            "https://generativelanguage.googleapis.com/v1",
        ] {
            for authorization in [
                v1alpha1::AuthorizationScheme::BearerToken,
                v1alpha1::AuthorizationScheme::XApiKey,
                v1alpha1::AuthorizationScheme::XGoogApiKey,
            ] {
                assert!(
                    !routed(&google_registration(
                        authorization,
                        base_url,
                        protocol,
                        "gemini-2.5-flash",
                    )),
                    "{protocol:?} {base_url} {authorization:?}",
                );
            }
        }
    }
}

#[test]
fn reviewed_gemini_route_requires_exact_public_endpoint_model_protocol_and_auth() {
    let routed = |registration: &v1alpha1::ProviderConnectionRegistration| {
        let state = ProviderConnectionState::default()
            .evolve(&registered_event(registration))
            .unwrap();
        responses_route(&state, v1alpha1::ProviderConnectionLifecycle::Pending).is_some()
    };

    assert!(routed(&google_registration(
        v1alpha1::AuthorizationScheme::XGoogApiKey,
        crate::provider_connection::google::BASE_URL,
        v1alpha1::ProviderProtocol::GeminiGenerateContent,
        "gemini-2.5-flash",
    )));
    for (authorization, base_url, protocol, model) in [
        (
            v1alpha1::AuthorizationScheme::BearerToken,
            crate::provider_connection::google::BASE_URL,
            v1alpha1::ProviderProtocol::GeminiGenerateContent,
            "gemini-2.5-flash",
        ),
        (
            v1alpha1::AuthorizationScheme::XGoogApiKey,
            "https://generativelanguage.googleapis.com/v1",
            v1alpha1::ProviderProtocol::GeminiGenerateContent,
            "gemini-2.5-flash",
        ),
        (
            v1alpha1::AuthorizationScheme::XGoogApiKey,
            crate::provider_connection::google::BASE_URL,
            v1alpha1::ProviderProtocol::GoogleGenerateContent,
            "gemini-2.5-flash",
        ),
        (
            v1alpha1::AuthorizationScheme::XGoogApiKey,
            crate::provider_connection::google::BASE_URL,
            v1alpha1::ProviderProtocol::GeminiGenerateContent,
            "not-gemini",
        ),
    ] {
        assert!(
            !routed(&google_registration(authorization, base_url, protocol, model)),
            "{protocol:?} {base_url} {model} {authorization:?}",
        );
    }
}

#[test]
fn hec_and_cloudflare_schemes_have_no_managed_route_for_any_provider_or_protocol() {
    for provider in [
        "openai",
        "bedrock",
        "anthropic",
        "google-gemini",
        "google",
        "splunk",
        "cloudflare-ai-gateway",
    ] {
        for protocol in [
            Protocol::OpenaiChatCompletions,
            Protocol::OpenaiResponses,
            Protocol::AnthropicMessages,
            Protocol::GeminiGenerateContent,
            Protocol::BedrockModelInvoke,
            Protocol::BedrockConverse,
            Protocol::GoogleGenerateContent,
            Protocol::GoogleRawPredict,
        ] {
            for scheme in [
                v1alpha1::AuthorizationScheme::HecToken,
                v1alpha1::AuthorizationScheme::CloudflareAiGateway,
            ] {
                assert!(
                    !managed_route_supports_scheme(provider, protocol, Some(scheme)),
                    "{provider} {protocol:?} {scheme:?}",
                );
            }
        }
    }
}

#[test]
fn managed_anthropic_routes_are_pinned_to_the_reviewed_destination_and_models() {
    let routed = |registration: &v1alpha1::ProviderConnectionRegistration| {
        let state = ProviderConnectionState::default()
            .evolve(&registered_event(registration))
            .unwrap();
        responses_route(&state, v1alpha1::ProviderConnectionLifecycle::Pending).is_some()
    };
    let anthropic = |base_url: &str| {
        anthropic_registration(
            v1alpha1::AuthorizationScheme::XApiKey,
            base_url,
            v1alpha1::ProviderProtocol::AnthropicMessages,
        )
    };
    assert!(routed(&anthropic(crate::provider_connection::anthropic::BASE_URL)));
    assert!(!routed(&anthropic("https://api.anthropic.com/v1")));

    let mut registration = anthropic(crate::provider_connection::anthropic::BASE_URL);
    let mut configuration = registration.configuration.take().unwrap();
    configuration.allowed_models[0].identifier.get_or_insert_default().value = "claude-3-7-sonnet-20250219".to_owned();
    registration.configuration_bytes = configuration.encode_to_vec();
    registration.configuration_digest = MessageField::some(Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256Digest::of(&registration.configuration_bytes).as_bytes().to_vec(),
    });
    registration.configuration = MessageField::some(configuration);
    assert!(!routed(&registration));
}

#[test]
fn newly_admitted_routes_have_no_unpinned_receipt_kind() {
    for kind in [
        "anthropic_messages_x_api_key_activation_v1",
        "gemini_generate_content_x_goog_api_key_activation_v1",
    ] {
        assert!(
            serde_json::from_value::<ValidationKind>(serde_json::json!(kind)).is_err(),
            "{kind}"
        );
    }
}

#[test]
fn legacy_chat_completions_receipts_stay_readable_and_current_kinds_require_a_pin() {
    let mut registration = registration();
    let mut configuration = registration.configuration.take().unwrap();
    configuration.open_ai_output_limit_field = Some(v1alpha1::OpenAiOutputLimitField::MaxCompletionTokens.into());
    registration.configuration_bytes = configuration.encode_to_vec();
    registration.configuration_digest = MessageField::some(Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256Digest::of(&registration.configuration_bytes).as_bytes().to_vec(),
    });
    registration.configuration = MessageField::some(configuration);
    let active = ProviderConnectionState::default()
        .evolve(&registered_event(&registration))
        .unwrap()
        .evolve(&activated_event(&registration))
        .unwrap();
    let tenant = tenant();
    let verify = |record: &ReceiptRecord| {
        let (bytes, id) = encode(record);
        verify_active_record(&bytes, &tenant, &active, &id)
    };

    let mut record = record_for(&tenant, &registration, revision(5), 100);
    record.kind = serde_json::from_value(serde_json::json!("openai_chat_completions_bearer_activation_v1")).unwrap();
    assert!(verify(&record).unwrap().is_none());

    record.kind = ValidationKind::OpenaiChatCompletionsBearerActivationV2;
    assert!(matches!(verify(&record), Err(Error::Malformed)));

    record.credential_pin = Some(CredentialPinRecord {
        version: 1,
        credential_sha256: hex::encode(Sha256Digest::of(b"fixture").as_bytes()),
    });
    assert!(verify(&record).unwrap().is_some());

    record.kind = ValidationKind::OpenaiChatCompletionsBearerActivationV1;
    assert!(matches!(verify(&record), Err(Error::Malformed)));
}

#[test]
fn anthropic_route_records_require_exact_x_api_key_route_and_live_receipt() {
    let tenant = tenant();
    let position = revision(5);
    let registration = anthropic_registration(
        v1alpha1::AuthorizationScheme::XApiKey,
        crate::provider_connection::anthropic::BASE_URL,
        v1alpha1::ProviderProtocol::AnthropicMessages,
    );
    let state = ProviderConnectionState::default()
        .evolve(&registered_event(&registration))
        .unwrap();
    let record = anthropic_record_for(&tenant, &registration, position, 100);
    assert!(verify_fixture(&record, &tenant, &state, position, 101).is_ok());

    let wrong_scheme = anthropic_registration(
        v1alpha1::AuthorizationScheme::BearerToken,
        crate::provider_connection::anthropic::BASE_URL,
        v1alpha1::ProviderProtocol::AnthropicMessages,
    );
    let wrong_scheme_state = ProviderConnectionState::default()
        .evolve(&registered_event(&wrong_scheme))
        .unwrap();
    assert!(matches!(
        verify_fixture(&record, &tenant, &wrong_scheme_state, position, 101),
        Err(Error::Mismatch)
    ));

    let wrong_host = anthropic_registration(
        v1alpha1::AuthorizationScheme::XApiKey,
        "https://api.anthropic.example",
        v1alpha1::ProviderProtocol::AnthropicMessages,
    );
    let wrong_host_state = ProviderConnectionState::default()
        .evolve(&registered_event(&wrong_host))
        .unwrap();
    assert!(matches!(
        verify_fixture(&record, &tenant, &wrong_host_state, position, 101),
        Err(Error::Mismatch)
    ));

    let wrong_protocol = anthropic_registration(
        v1alpha1::AuthorizationScheme::XApiKey,
        crate::provider_connection::anthropic::BASE_URL,
        v1alpha1::ProviderProtocol::OpenaiResponses,
    );
    let wrong_protocol_state = ProviderConnectionState::default()
        .evolve(&registered_event(&wrong_protocol))
        .unwrap();
    assert!(matches!(
        verify_fixture(&record, &tenant, &wrong_protocol_state, position, 101),
        Err(Error::Mismatch)
    ));

    let mut missing_pin = anthropic_record_for(&tenant, &registration, position, 100);
    missing_pin.credential_pin = None;
    assert!(matches!(
        verify_fixture(&missing_pin, &tenant, &state, position, 101),
        Err(Error::Malformed)
    ));

    let mut expired = anthropic_record_for(&tenant, &registration, position, 100);
    expired.expires_at = 101;
    assert!(matches!(
        verify_fixture(&expired, &tenant, &state, position, 101),
        Err(Error::Expired)
    ));

    let revoked = state.clone().evolve(&revoked_event(&registration)).unwrap();
    assert!(matches!(
        verify_fixture(&record, &tenant, &revoked, position, 101),
        Err(Error::Mismatch)
    ));
}

#[test]
fn only_v3_openai_receipts_carry_a_canonical_non_nil_command() {
    let (registration, _) = state_with_subject(None);
    let tenant = tenant();
    let mut record = record_for(&tenant, &registration, revision(5), 100);
    record.kind = ValidationKind::OpenaiResponsesBearerActivationV3;
    let command = uuid::Uuid::new_v4();
    let mut value = serde_json::to_value(&record).unwrap();
    let decode = |value: &serde_json::Value| {
        let bytes = serde_json::to_vec(value).unwrap();
        let id = ProviderValidationId::parse(hex::encode(Sha256Digest::of(&bytes).as_bytes())).unwrap();
        receipt_record(&bytes, &tenant, &id)
    };
    assert!(matches!(decode(&value), Err(Error::Malformed)));
    for invalid in [
        uuid::Uuid::nil().to_string(),
        command.simple().to_string(),
        "invalid".to_owned(),
    ] {
        value["command_id"] = invalid.into();
        assert!(matches!(decode(&value), Err(Error::Malformed)));
    }
    value["command_id"] = command.to_string().into();
    assert_eq!(decode(&value).unwrap().command_id, Some(CommandId::new(command)));
    for kind in [
        ValidationKind::OpenaiResponsesBearerActivationV1,
        ValidationKind::OpenaiResponsesBearerActivationV2,
    ] {
        value["kind"] = serde_json::to_value(kind).unwrap();
        assert!(matches!(decode(&value), Err(Error::Malformed)));
    }
}

#[test]
fn checks_receipt_purpose_window_and_exact_pending_route() {
    let (registration, state) = state_with_subject(Some("provider-subject-1"));
    let tenant = tenant();
    let position = revision(5);
    let mut record = record_for(&tenant, &registration, position, 100);
    let verified = verify_fixture(&record, &tenant, &state, position, 101).unwrap();
    assert_eq!(verified.expires_at(), UNIX_EPOCH + Duration::from_secs(160));
    assert_eq!(verified.into_validation().evidence().binding_id.as_str(), "binding-1");

    for time in [99, 160] {
        assert!(matches!(
            verify_fixture(&record, &tenant, &state, position, time),
            Err(Error::Expired)
        ));
    }
    assert!(matches!(
        verify_fixture(&record, &tenant, &state, revision(6), 101),
        Err(Error::Mismatch)
    ));
    let revoked = state.clone().evolve(&revoked_event(&registration)).unwrap();
    assert!(matches!(
        verify_fixture(&record, &tenant, &revoked, position, 101),
        Err(Error::Mismatch)
    ));

    let (bytes, _) = encode(&record);
    let mut other_purpose: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    other_purpose["kind"] = serde_json::json!("discovery");
    let bytes = serde_json::to_vec(&other_purpose).unwrap();
    let id = ProviderValidationId::parse(hex::encode(Sha256Digest::of(&bytes).as_bytes())).unwrap();
    assert!(matches!(
        verify_record(
            &bytes,
            &tenant,
            &state,
            position,
            &id,
            UNIX_EPOCH + Duration::from_secs(101)
        ),
        Err(Error::Malformed)
    ));

    record.catalog_definition_sha256 = hex::encode(Sha256Digest::of(b"another model definition").as_bytes());
    assert!(matches!(
        verify_fixture(&record, &tenant, &state, position, 101),
        Err(Error::Mismatch)
    ));
    record = record_for(&tenant, &registration, position, 100);
    record.served_model = "another-model".to_owned();
    assert!(matches!(
        verify_fixture(&record, &tenant, &state, position, 101),
        Err(Error::Mismatch)
    ));
    record = record_for(&tenant, &registration, position, 100);
    record.base_url = "https://example.com/v1".to_owned();
    assert!(matches!(
        verify_fixture(&record, &tenant, &state, position, 101),
        Err(Error::Mismatch)
    ));
    record = record_for(&tenant, &registration, position, 100);
    record.connection_id = "another-connection".into();
    assert!(matches!(
        verify_fixture(&record, &tenant, &state, position, 101),
        Err(Error::Mismatch)
    ));
    record = record_for(&tenant, &registration, position, 100);
    record.binding_id = "another-binding".into();
    assert!(matches!(
        verify_fixture(&record, &tenant, &state, position, 101),
        Err(Error::Mismatch)
    ));
    record = record_for(&tenant, &registration, position, 100);
    record.configuration_sha256 = hex::encode(Sha256Digest::of(b"another configuration").as_bytes());
    assert!(matches!(
        verify_fixture(&record, &tenant, &state, position, 101),
        Err(Error::Mismatch)
    ));
    record = record_for(&tenant, &registration, position, 100);
    record.binding_configuration_sha256 = hex::encode(Sha256Digest::of(b"another binding").as_bytes());
    assert!(matches!(
        verify_fixture(&record, &tenant, &state, position, 101),
        Err(Error::Mismatch)
    ));
    record = record_for(&tenant, &registration, position, 100);
    record.provider_subject = SubjectEvidence::Unavailable;
    assert!(matches!(
        verify_fixture(&record, &tenant, &state, position, 101),
        Err(Error::Mismatch)
    ));
}

fn stream_config() -> Config {
    Config {
        name: PROVIDER_VALIDATION_STREAM.to_owned(),
        subjects: vec![PROVIDER_VALIDATION_SUBJECTS.to_owned()],
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        ..Default::default()
    }
}

#[test]
fn refuses_mutable_or_overbroad_receipt_streams() {
    let config = stream_config();
    validate_stream(&config).unwrap();
    assert!(matches!(
        validate_stream(&Config {
            deny_purge: false,
            ..config.clone()
        }),
        Err(ProviderValidationReceiptError::Protection(_))
    ));
    assert!(matches!(
        validate_stream(&Config {
            subjects: vec![format!("{SUBJECT_PREFIX}.>")],
            ..config
        }),
        Err(ProviderValidationReceiptError::Topology)
    ));
}

pub(in crate::provider_connection) async fn publish_fixture(
    js: &Context,
    tenant: &TenantAccount,
    registration: &v1alpha1::ProviderConnectionRegistration,
    revision: StreamPosition,
) -> ProviderValidationId {
    js.create_stream(stream_config()).await.unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let (bytes, id) = encode(&record_for(tenant, registration, revision, now));
    js.publish(receipt_subject(tenant, &id).unwrap(), bytes.into())
        .await
        .unwrap()
        .await
        .unwrap();
    id
}

pub(in crate::provider_connection) async fn publish_fixture_with_pin(
    js: &Context,
    tenant: &TenantAccount,
    registration: &v1alpha1::ProviderConnectionRegistration,
    revision: StreamPosition,
    version: CredentialVersion,
    digest: &Sha256Digest,
) -> ProviderValidationId {
    js.create_stream(stream_config()).await.unwrap();
    let receipts = ProviderValidationReceipts::open(js).await.unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let mut record = record_for(tenant, registration, revision, now);
    record.kind = ValidationKind::OpenaiResponsesBearerActivationV2;
    record.credential_pin = Some(CredentialPinRecord {
        version: version.get(),
        credential_sha256: hex::encode(digest.as_bytes()),
    });
    issuer::publish_receipt(&receipts, tenant, &record).await.unwrap()
}

#[tokio::test]
async fn reads_exact_immutable_receipt_under_authenticated_tenant() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let owner = tenant();
    let other = tenant();
    let (registration, state) = state_with_subject(None);
    let position = revision(19);
    let id = publish_fixture(&js, &owner, &registration, position).await;
    let receipts = ProviderValidationReceipts::open(&js).await.unwrap();
    let subject = receipt_subject(&owner, &id).unwrap();

    let verified = receipts
        .verify(&owner, &state, position, &id)
        .await
        .unwrap()
        .into_validation();
    assert_eq!(verified.validation_id(), &id);
    assert_eq!(verified.evidence().provider_subject, None);
    let command = ActivateProviderConnection::from_trusted_validation(
        &ProviderConnectionId::try_from(registration.id.as_option().unwrap()).unwrap(),
        verified,
    )
    .unwrap();
    let (active, _) = evaluate_decision(state.clone(), &command).unwrap();
    assert!(
        receipts
            .active_credential_pin(&owner, &active, &id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        receipts.verify(&other, &state, position, &id).await,
        Err(Error::NotFound)
    ));

    js.publish(subject, "{}".into()).await.unwrap().await.unwrap();
    assert!(matches!(
        receipts.verify(&owner, &state, position, &id).await,
        Err(Error::Integrity)
    ));
}

#[tokio::test]
async fn publishes_a_first_write_only_receipt_and_pins_the_active_credential() {
    check_active_pin(None).await;
}

#[tokio::test]
async fn signed_in_receipt_pins_the_session_credential_after_activation() {
    check_active_pin(Some(CommandId::new(uuid::Uuid::new_v4()))).await;
}

async fn check_active_pin(command_id: Option<CommandId>) {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    js.create_stream(stream_config()).await.unwrap();
    let receipts = ProviderValidationReceipts::open(&js).await.unwrap();

    let tenant = tenant();
    let (registration, pending) = state_with_subject(None);
    let position = revision(19);
    let issued_at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let mut record = record_for(&tenant, &registration, position, issued_at);
    let fingerprint = Sha256Digest::of(b"custody-assigned credential digest");
    record.command_id = command_id;
    record.kind = match command_id {
        None => ValidationKind::OpenaiResponsesBearerActivationV2,
        Some(_) => ValidationKind::OpenaiResponsesBearerActivationV3,
    };
    record.credential_pin = Some(CredentialPinRecord {
        version: 7,
        credential_sha256: hex::encode(fingerprint.as_bytes()),
    });
    let id = issuer::publish_receipt(&receipts, &tenant, &record).await.unwrap();
    assert!(issuer::publish_receipt(&receipts, &tenant, &record).await.is_err());

    let verified = receipts.verify(&tenant, &pending, position, &id).await.unwrap();
    assert_eq!(verified.command_id(), command_id);
    let pin = verified.credential_pin().unwrap();
    assert_eq!(pin.version().get(), 7);
    assert_eq!(pin.credential_digest(), &fingerprint);
    let connection = ProviderConnectionId::parse(record.connection_id.clone()).unwrap();
    let command = ActivateProviderConnection::from_trusted_validation(&connection, verified.into_validation()).unwrap();
    let (active, _) = evaluate_decision(pending.clone(), &command).unwrap();
    assert!(matches!(
        receipts.active_credential_pin(&tenant, &pending, &id).await,
        Err(Error::Mismatch)
    ));
    let pin = receipts
        .active_credential_pin(&tenant, &active, &id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pin.version().get(), 7);
    assert_eq!(pin.credential_digest(), &fingerprint);
    let revoked = active.clone().evolve(&revoked_event(&registration)).unwrap();
    assert!(matches!(
        receipts.active_credential_pin(&tenant, &revoked, &id).await,
        Err(Error::Mismatch)
    ));

    record.issued_at = 10;
    record.expires_at = 11;
    let (bytes, expired_id) = encode(&record);
    assert!(matches!(
        verify_record(&bytes, &tenant, &pending, position, &expired_id, SystemTime::now()),
        Err(Error::Expired)
    ));
    let expired_pin = verify_active_record(&bytes, &tenant, &active, &expired_id)
        .unwrap()
        .unwrap();
    assert_eq!(expired_pin, pin);
}

#[test]
fn converse_receipts_require_a_version_pin_and_cannot_activate_responses() {
    let tenant = tenant();
    let (registration, pending) = state_with_subject(None);
    let position = revision(19);
    let mut record = record_for(&tenant, &registration, position, 1000);
    record.kind = ValidationKind::BedrockConverseBearerActivationV1;
    assert!(matches!(record.validated_pin(), Err(Error::Malformed)));
    record.credential_pin = Some(CredentialPinRecord {
        version: 1,
        credential_sha256: hex::encode(Sha256Digest::of(b"custody pin").as_bytes()),
    });
    assert!(matches!(
        verify_fixture(&record, &tenant, &pending, position, 1001),
        Err(Error::Mismatch)
    ));
    record.kind = ValidationKind::BedrockConverseBearerActivationV2;
    assert!(matches!(
        verify_fixture(&record, &tenant, &pending, position, 1001),
        Err(Error::Malformed)
    ));
}
