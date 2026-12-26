use buffa::{EnumValue, Message, MessageField};
use nkeys::{KeyPair, XKey};
use trogonai_harness_gateway::PRIMARY_MAX_OUTPUT_TOKENS;
use trogonai_proto::model_access::provider_management::v1alpha1::{
    ProviderAuthenticationSpecification, ProviderFederationConfiguration,
    provider_authentication_specification::Method as AuthenticationMethod,
    provider_federation_configuration::Target as FederationTarget,
};

use super::*;
use v1alpha1::credential_binding_configuration::Authentication;
use v1alpha1::gateway_authentication::Mode;
use v1alpha1::{AuthorizationScheme as Scheme, ProviderProtocol as Protocol};

#[test]
fn only_accepts_the_pinned_model_and_a_streaming_request() {
    let valid = br#"{ "model": "pinned-model", "stream": true, "input": "hello" }"#;
    assert!(validate_request(valid, "pinned-model").is_ok());
    for request in [
        br#"{"model":"other","stream":true}"#.as_slice(),
        br#"{"model":"pinned-model","stream":false}"#.as_slice(),
        br#"{"model":"pinned-model"}"#.as_slice(),
        br#"{"model":"pinned-model","model":"other","stream":true}"#.as_slice(),
    ] {
        assert!(matches!(
            validate_request(request, "pinned-model"),
            Err(ModelRequestError::InvalidRequest)
        ));
    }
}

#[test]
fn derives_the_exact_native_endpoint_from_active_model_configuration() {
    let state = ProviderConnectionState::from(state_v1::State {
        state: Some(state_v1::state::State::Present(Box::new(
            state_v1::ProviderConnection {
                lifecycle: EnumValue::from(v1alpha1::ProviderConnectionLifecycle::Active),
                routing_policy: MessageField::some(v1alpha1::ProviderRoutingPolicy {
                    eligibility: EnumValue::from(v1alpha1::ProviderRoutingEligibility::Enabled),
                    ..Default::default()
                }),
                configuration: MessageField::some(v1alpha1::ProviderConnectionConfiguration {
                    provider: MessageField::some(v1alpha1::ProviderId {
                        value: "openai".to_owned(),
                    }),
                    access_scope: EnumValue::from(v1alpha1::ProviderAccessScope::Managed),
                    endpoint: MessageField::some(v1alpha1::ProviderEndpoint {
                        endpoint: Some(v1alpha1::provider_endpoint::Endpoint::Network(Box::new(
                            v1alpha1::NetworkEndpoint {
                                base_url: "https://api.openai.com/v1".to_owned(),
                            },
                        ))),
                    }),
                    allowed_models: vec![v1alpha1::ProviderModelOffering {
                        identifier: MessageField::some(v1alpha1::ProviderModelIdentifier {
                            value: "pinned-model".to_owned(),
                        }),
                        ..Default::default()
                    }],
                    supported_protocols: vec![EnumValue::from(v1alpha1::ProviderProtocol::OpenaiResponses)],
                    ..Default::default()
                }),
                ..Default::default()
            },
        ))),
    });
    assert_eq!(
        responses_uri(&state, "pinned-model").unwrap(),
        "https://api.openai.com/v1/responses".parse::<Uri>().unwrap()
    );
    assert!(matches!(
        responses_uri(&state, "other"),
        Err(ModelRequestError::RouteDenied)
    ));
    assert!(matches!(
        responses_uri(&ProviderConnectionState::default(), "pinned-model"),
        Err(ModelRequestError::RouteDenied)
    ));
}

#[test]
fn derives_the_exact_anthropic_messages_endpoint_and_protocol_headers() {
    let binding_configuration = v1alpha1::CredentialBindingConfiguration {
        contract_version: "1".to_owned(),
        authentication: Some(
            v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(Box::new(
                v1alpha1::StoredApiKeyAuthentication {
                    secret_ref: MessageField::some(v1alpha1::SecretRef {
                        value: "secret://providers/anthropic/binding-1".to_owned(),
                    }),
                    authorization: EnumValue::from(v1alpha1::AuthorizationScheme::XApiKey),
                },
            )),
        ),
    };
    let state = ProviderConnectionState::from(state_v1::State {
        state: Some(state_v1::state::State::Present(Box::new(
            state_v1::ProviderConnection {
                lifecycle: EnumValue::from(v1alpha1::ProviderConnectionLifecycle::Active),
                routing_policy: MessageField::some(v1alpha1::ProviderRoutingPolicy {
                    eligibility: EnumValue::from(v1alpha1::ProviderRoutingEligibility::Enabled),
                    ..Default::default()
                }),
                configuration: MessageField::some(v1alpha1::ProviderConnectionConfiguration {
                    provider: MessageField::some(v1alpha1::ProviderId {
                        value: "anthropic".to_owned(),
                    }),
                    access_scope: EnumValue::from(v1alpha1::ProviderAccessScope::Managed),
                    endpoint: MessageField::some(v1alpha1::ProviderEndpoint {
                        endpoint: Some(v1alpha1::provider_endpoint::Endpoint::Network(Box::new(
                            v1alpha1::NetworkEndpoint {
                                base_url: "https://api.anthropic.com".to_owned(),
                            },
                        ))),
                    }),
                    allowed_models: vec![v1alpha1::ProviderModelOffering {
                        identifier: MessageField::some(v1alpha1::ProviderModelIdentifier {
                            value: "claude-sonnet-4-5-20250929".to_owned(),
                        }),
                        ..Default::default()
                    }],
                    supported_protocols: vec![EnumValue::from(v1alpha1::ProviderProtocol::AnthropicMessages)],
                    ..Default::default()
                }),
                bindings: vec![state_v1::BindingState {
                    lifecycle: EnumValue::from(v1alpha1::CredentialBindingLifecycle::Active),
                    binding: MessageField::some(v1alpha1::CredentialBinding {
                        id: MessageField::some(v1alpha1::CredentialBindingId {
                            value: "binding-1".to_owned(),
                        }),
                        configuration: MessageField::some(binding_configuration),
                        ..Default::default()
                    }),
                }],
                ..Default::default()
            },
        ))),
    });
    let model = "claude-sonnet-4-5-20250929";
    assert_eq!(
        configured_uri(&state, model, true).unwrap(),
        "https://api.anthropic.com/v1/messages".parse::<Uri>().unwrap()
    );
    assert_eq!(
        configured_anthropic_uri(&state, model).unwrap(),
        configured_uri(&state, model, true).unwrap()
    );
    let request = serde_json::json!({
        "model": model,
        "messages": [{"role": "user", "content": "hello"}],
        "max_tokens": 256,
        "stream": true
    });
    let (uri, headers) = request_endpoint(&state, model, &serde_json::to_vec(&request).unwrap()).unwrap();
    assert_eq!(uri, "https://api.anthropic.com/v1/messages".parse::<Uri>().unwrap());
    assert_eq!(headers["anthropic-version"], "2023-06-01");
    assert_eq!(headers[ACCEPT], "text/event-stream");
    assert_eq!(headers[CONTENT_TYPE], "application/json");
    assert!(headers.get("x-api-key").is_none());
    assert!(matches!(
        request_endpoint(&state, model, br#"{}"#),
        Err(ModelRequestError::InvalidRequest)
    ));
}

#[test]
fn derives_the_exact_google_gemini_stream_endpoint_and_protocol_headers() {
    let binding_configuration = v1alpha1::CredentialBindingConfiguration {
        contract_version: "1".to_owned(),
        authentication: Some(
            v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(Box::new(
                v1alpha1::StoredApiKeyAuthentication {
                    secret_ref: MessageField::some(v1alpha1::SecretRef {
                        value: "secret://providers/google-gemini/binding-1".to_owned(),
                    }),
                    authorization: EnumValue::from(v1alpha1::AuthorizationScheme::XGoogApiKey),
                },
            )),
        ),
    };
    let state = ProviderConnectionState::from(state_v1::State {
        state: Some(state_v1::state::State::Present(Box::new(
            state_v1::ProviderConnection {
                lifecycle: EnumValue::from(v1alpha1::ProviderConnectionLifecycle::Active),
                routing_policy: MessageField::some(v1alpha1::ProviderRoutingPolicy {
                    eligibility: EnumValue::from(v1alpha1::ProviderRoutingEligibility::Enabled),
                    ..Default::default()
                }),
                configuration: MessageField::some(v1alpha1::ProviderConnectionConfiguration {
                    provider: MessageField::some(v1alpha1::ProviderId {
                        value: "google-gemini".to_owned(),
                    }),
                    access_scope: EnumValue::from(v1alpha1::ProviderAccessScope::Managed),
                    endpoint: MessageField::some(v1alpha1::ProviderEndpoint {
                        endpoint: Some(v1alpha1::provider_endpoint::Endpoint::Network(Box::new(
                            v1alpha1::NetworkEndpoint {
                                base_url: "https://generativelanguage.googleapis.com/v1beta".to_owned(),
                            },
                        ))),
                    }),
                    allowed_models: vec![v1alpha1::ProviderModelOffering {
                        identifier: MessageField::some(v1alpha1::ProviderModelIdentifier {
                            value: "gemini-2.5-flash".to_owned(),
                        }),
                        ..Default::default()
                    }],
                    supported_protocols: vec![EnumValue::from(v1alpha1::ProviderProtocol::GeminiGenerateContent)],
                    ..Default::default()
                }),
                bindings: vec![state_v1::BindingState {
                    lifecycle: EnumValue::from(v1alpha1::CredentialBindingLifecycle::Active),
                    binding: MessageField::some(v1alpha1::CredentialBinding {
                        id: MessageField::some(v1alpha1::CredentialBindingId {
                            value: "binding-1".to_owned(),
                        }),
                        configuration: MessageField::some(binding_configuration),
                        ..Default::default()
                    }),
                }],
                ..Default::default()
            },
        ))),
    });
    let model = "gemini-2.5-flash";
    assert_eq!(
        configured_google_uri(&state, model).unwrap(),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
            .parse::<Uri>()
            .unwrap()
    );
    let request = google::request_body("hello", PRIMARY_MAX_OUTPUT_TOKENS).unwrap();
    let (uri, headers) = request_endpoint(&state, model, &request).unwrap();
    assert_eq!(uri, configured_google_uri(&state, model).unwrap());
    assert_eq!(headers[ACCEPT], "text/event-stream");
    assert_eq!(headers[CONTENT_TYPE], "application/json");
    assert!(headers.get("x-goog-api-key").is_none());
    assert!(matches!(
        request_endpoint(&state, model, br#"{}"#),
        Err(ModelRequestError::InvalidRequest)
    ));
}

#[test]
fn managed_drivers_refuse_unreviewed_destinations_and_models() {
    let state = |provider: &str, protocol: v1alpha1::ProviderProtocol, base_url: &str, model: &str| {
        ProviderConnectionState::from(state_v1::State {
            state: Some(state_v1::state::State::Present(Box::new(
                state_v1::ProviderConnection {
                    lifecycle: EnumValue::from(v1alpha1::ProviderConnectionLifecycle::Active),
                    routing_policy: MessageField::some(v1alpha1::ProviderRoutingPolicy {
                        eligibility: EnumValue::from(v1alpha1::ProviderRoutingEligibility::Enabled),
                        ..Default::default()
                    }),
                    configuration: MessageField::some(v1alpha1::ProviderConnectionConfiguration {
                        provider: MessageField::some(v1alpha1::ProviderId {
                            value: provider.to_owned(),
                        }),
                        access_scope: EnumValue::from(v1alpha1::ProviderAccessScope::Managed),
                        endpoint: MessageField::some(v1alpha1::ProviderEndpoint {
                            endpoint: Some(v1alpha1::provider_endpoint::Endpoint::Network(Box::new(
                                v1alpha1::NetworkEndpoint {
                                    base_url: base_url.to_owned(),
                                },
                            ))),
                        }),
                        allowed_models: vec![v1alpha1::ProviderModelOffering {
                            identifier: MessageField::some(v1alpha1::ProviderModelIdentifier {
                                value: model.to_owned(),
                            }),
                            ..Default::default()
                        }],
                        supported_protocols: vec![EnumValue::from(protocol)],
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ))),
        })
    };
    let openai = |base_url: &str| {
        configured_uri(
            &state(
                "openai",
                v1alpha1::ProviderProtocol::OpenaiResponses,
                base_url,
                "gpt-4.1",
            ),
            "gpt-4.1",
            false,
        )
    };
    assert_eq!(
        openai("https://api.openai.com/v1").unwrap(),
        "https://api.openai.com/v1/responses".parse::<Uri>().unwrap()
    );
    for base_url in ["https://provider.example/v1", "https://api.openai.com/other"] {
        assert!(
            matches!(openai(base_url), Err(ModelRequestError::RouteDenied)),
            "{base_url}"
        );
    }

    for base_url in ["https://provider.example/v1", "https://api.openai.com/v1/"] {
        assert!(
            matches!(
                configured_uri(
                    &state(
                        "openai",
                        v1alpha1::ProviderProtocol::OpenaiChatCompletions,
                        base_url,
                        "gpt-4.1"
                    ),
                    "gpt-4.1",
                    false,
                ),
                Err(ModelRequestError::RouteDenied)
            ),
            "{base_url}"
        );
    }

    let nova = "amazon.nova-micro-v1:0";
    let east = "https://bedrock-runtime.us-east-1.amazonaws.com";
    let bedrock = |protocol, base_url: &str, model: &str, management| {
        configured_uri(&state("bedrock", protocol, base_url, model), model, management)
    };
    let invoke = v1alpha1::ProviderProtocol::BedrockModelInvoke;
    assert_eq!(
        bedrock(invoke, east, nova, true).unwrap(),
        format!("{east}/model/amazon.nova-micro-v1%3A0/invoke")
            .parse::<Uri>()
            .unwrap()
    );
    for denied in [
        bedrock(invoke, east, nova, false),
        bedrock(invoke, "https://bedrock-runtime.us-west-2.amazonaws.com", nova, true),
        bedrock(invoke, east, "amazon.nova-premier-v1:0", true),
        bedrock(v1alpha1::ProviderProtocol::AnthropicMessages, east, nova, true),
    ] {
        assert!(matches!(denied, Err(ModelRequestError::RouteDenied)));
    }
    let legacy = "claude-3-7-sonnet-20250219";
    assert!(matches!(
        configured_uri(
            &state(
                "anthropic",
                v1alpha1::ProviderProtocol::AnthropicMessages,
                "https://api.anthropic.com",
                legacy,
            ),
            legacy,
            false,
        ),
        Err(ModelRequestError::RouteDenied)
    ));
}

#[test]
fn the_operator_stream_command_refuses_both_bedrock_apis() {
    let model = "amazon.nova-micro-v1:0";
    let state = |protocol: v1alpha1::ProviderProtocol| {
        let authentication = v1alpha1::StoredApiKeyAuthentication {
            authorization: EnumValue::from(v1alpha1::AuthorizationScheme::BearerToken),
            ..Default::default()
        };
        ProviderConnectionState::from(state_v1::State {
            state: Some(state_v1::state::State::Present(Box::new(
                state_v1::ProviderConnection {
                    lifecycle: EnumValue::from(v1alpha1::ProviderConnectionLifecycle::Active),
                    routing_policy: MessageField::some(v1alpha1::ProviderRoutingPolicy {
                        eligibility: EnumValue::from(v1alpha1::ProviderRoutingEligibility::Enabled),
                        ..Default::default()
                    }),
                    configuration: MessageField::some(v1alpha1::ProviderConnectionConfiguration {
                        provider: MessageField::some(v1alpha1::ProviderId {
                            value: "bedrock".to_owned(),
                        }),
                        access_scope: EnumValue::from(v1alpha1::ProviderAccessScope::Managed),
                        endpoint: MessageField::some(v1alpha1::ProviderEndpoint {
                            endpoint: Some(v1alpha1::provider_endpoint::Endpoint::Network(Box::new(
                                v1alpha1::NetworkEndpoint {
                                    base_url: "https://bedrock-runtime.us-east-1.amazonaws.com".to_owned(),
                                },
                            ))),
                        }),
                        allowed_models: vec![v1alpha1::ProviderModelOffering {
                            identifier: MessageField::some(v1alpha1::ProviderModelIdentifier {
                                value: model.to_owned(),
                            }),
                            ..Default::default()
                        }],
                        supported_protocols: vec![EnumValue::from(protocol)],
                        ..Default::default()
                    }),
                    bindings: vec![state_v1::BindingState {
                        lifecycle: EnumValue::from(v1alpha1::CredentialBindingLifecycle::Active),
                        binding: MessageField::some(v1alpha1::CredentialBinding {
                            configuration: MessageField::some(v1alpha1::CredentialBindingConfiguration {
                                authentication: Some(
                                    v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(Box::new(
                                        authentication,
                                    )),
                                ),
                                ..Default::default()
                            }),
                            ..Default::default()
                        }),
                    }],
                    ..Default::default()
                },
            ))),
        })
    };
    // Neither a Bedrock body nor a Responses-shaped one may reach the provider.
    let bedrock_body = br#"{"messages":[{"role":"user","content":[{"text":"hi"}]}]}"#.as_slice();
    let responses_body = br#"{"model":"amazon.nova-micro-v1:0","stream":true,"input":"hi"}"#.as_slice();
    for protocol in [
        v1alpha1::ProviderProtocol::BedrockModelInvoke,
        v1alpha1::ProviderProtocol::BedrockConverse,
        v1alpha1::ProviderProtocol::OpenaiResponses,
    ] {
        for body in [bedrock_body, responses_body] {
            assert!(
                matches!(
                    request_endpoint(&state(protocol), model, body),
                    Err(ModelRequestError::RouteDenied)
                ),
                "{protocol:?}"
            );
        }
    }
}

#[test]
fn google_protocols_cannot_fall_through_to_a_reviewed_gateway_driver() {
    let state = |provider: &str, protocol: v1alpha1::ProviderProtocol, base_url: &str, model: &str| {
        ProviderConnectionState::from(state_v1::State {
            state: Some(state_v1::state::State::Present(Box::new(
                state_v1::ProviderConnection {
                    lifecycle: EnumValue::from(v1alpha1::ProviderConnectionLifecycle::Active),
                    routing_policy: MessageField::some(v1alpha1::ProviderRoutingPolicy {
                        eligibility: EnumValue::from(v1alpha1::ProviderRoutingEligibility::Enabled),
                        ..Default::default()
                    }),
                    configuration: MessageField::some(v1alpha1::ProviderConnectionConfiguration {
                        provider: MessageField::some(v1alpha1::ProviderId {
                            value: provider.to_owned(),
                        }),
                        access_scope: EnumValue::from(v1alpha1::ProviderAccessScope::Managed),
                        endpoint: MessageField::some(v1alpha1::ProviderEndpoint {
                            endpoint: Some(v1alpha1::provider_endpoint::Endpoint::Network(Box::new(
                                v1alpha1::NetworkEndpoint {
                                    base_url: base_url.to_owned(),
                                },
                            ))),
                        }),
                        allowed_models: vec![v1alpha1::ProviderModelOffering {
                            identifier: MessageField::some(v1alpha1::ProviderModelIdentifier {
                                value: model.to_owned(),
                            }),
                            ..Default::default()
                        }],
                        supported_protocols: vec![EnumValue::from(protocol)],
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ))),
        })
    };

    for protocol in [
        v1alpha1::ProviderProtocol::GoogleGenerateContent,
        v1alpha1::ProviderProtocol::GoogleRawPredict,
    ] {
        let state = state(
            "google",
            protocol,
            "https://generativelanguage.googleapis.com/v1beta",
            "gemini-2.5-flash",
        );
        assert!(matches!(
            configured_uri(&state, "gemini-2.5-flash", false),
            Err(ModelRequestError::RouteDenied)
        ));
    }

    // Neither does the reviewed public Gemini route serve a Vertex endpoint.
    let vertex = state(
        "google-gemini",
        v1alpha1::ProviderProtocol::GeminiGenerateContent,
        "https://us-central1-aiplatform.googleapis.com/v1/projects/acme-models/locations/us-central1/publishers/google",
        "gemini-2.5-flash",
    );
    assert!(matches!(
        configured_uri(&vertex, "gemini-2.5-flash", false),
        Err(ModelRequestError::RouteDenied)
    ));

    // A future Google protocol also cannot borrow the generic OpenAI
    // `/responses` path merely by naming that protocol alongside the endpoint.
    let state = state(
        "google",
        v1alpha1::ProviderProtocol::OpenaiResponses,
        "https://generativelanguage.googleapis.com/v1beta",
        "gemini-2.5-flash",
    );
    assert!(matches!(
        configured_uri(&state, "gemini-2.5-flash", false),
        Err(ModelRequestError::RouteDenied)
    ));
}

#[test]
fn openai_fronted_by_cloudflare_ai_gateway_has_no_configured_driver() {
    let state = |protocol: Protocol, scheme: Scheme| {
        let authentication = v1alpha1::StoredApiKeyAuthentication {
            authorization: EnumValue::from(scheme),
            ..Default::default()
        };
        ProviderConnectionState::from(state_v1::State {
            state: Some(state_v1::state::State::Present(Box::new(
                state_v1::ProviderConnection {
                    lifecycle: EnumValue::from(v1alpha1::ProviderConnectionLifecycle::Active),
                    routing_policy: MessageField::some(v1alpha1::ProviderRoutingPolicy {
                        eligibility: EnumValue::from(v1alpha1::ProviderRoutingEligibility::Enabled),
                        ..Default::default()
                    }),
                    configuration: MessageField::some(v1alpha1::ProviderConnectionConfiguration {
                        provider: MessageField::some(v1alpha1::ProviderId {
                            value: "openai".to_owned(),
                        }),
                        access_scope: EnumValue::from(v1alpha1::ProviderAccessScope::Managed),
                        endpoint: MessageField::some(v1alpha1::ProviderEndpoint {
                            endpoint: Some(v1alpha1::provider_endpoint::Endpoint::Network(Box::new(
                                v1alpha1::NetworkEndpoint {
                                    base_url: "https://gateway.ai.cloudflare.com/v1/0123456789abcdef0123456789abcdef/reviewed-gateway/openai".to_owned(),
                                },
                            ))),
                        }),
                        allowed_models: vec![v1alpha1::ProviderModelOffering {
                            identifier: MessageField::some(v1alpha1::ProviderModelIdentifier {
                                value: "gpt-4.1-2025-04-14".to_owned(),
                            }),
                            ..Default::default()
                        }],
                        supported_protocols: vec![EnumValue::from(protocol)],
                        open_ai_output_limit_field: Some(EnumValue::from(
                            v1alpha1::OpenAiOutputLimitField::MaxCompletionTokens,
                        )),
                        ..Default::default()
                    }),
                    bindings: vec![state_v1::BindingState {
                        lifecycle: EnumValue::from(v1alpha1::CredentialBindingLifecycle::Active),
                        binding: MessageField::some(v1alpha1::CredentialBinding {
                            configuration: MessageField::some(v1alpha1::CredentialBindingConfiguration {
                                authentication: Some(
                                    v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(Box::new(
                                        authentication,
                                    )),
                                ),
                                ..Default::default()
                            }),
                            ..Default::default()
                        }),
                    }],
                    ..Default::default()
                },
            ))),
        })
    };

    let model = "gpt-4.1-2025-04-14";
    let chat = chat_completions::request_body(
        model,
        "hello",
        16,
        chat_completions::OutputLimitField::MaxCompletionTokens,
    )
    .unwrap();
    let responses = br#"{"model":"gpt-4.1-2025-04-14","stream":true,"input":"hello"}"#.to_vec();
    for (protocol, body) in [
        (Protocol::OpenaiChatCompletions, chat),
        (Protocol::OpenaiResponses, responses),
    ] {
        for scheme in [Scheme::BearerToken, Scheme::CloudflareAiGateway] {
            assert!(
                matches!(
                    request_endpoint(&state(protocol, scheme), model, &body),
                    Err(ModelRequestError::RouteDenied)
                ),
                "{protocol:?} {scheme:?}"
            );
        }
    }
}

#[test]
fn hec_and_cloudflare_bindings_are_unsupported_by_every_configured_driver() {
    let supports = |provider: &str, protocol: Protocol, scheme: Scheme| {
        let authentication = v1alpha1::StoredApiKeyAuthentication {
            authorization: EnumValue::from(scheme),
            ..Default::default()
        };
        let configuration = v1alpha1::ProviderConnectionConfiguration {
            provider: MessageField::some(v1alpha1::ProviderId {
                value: provider.to_owned(),
            }),
            supported_protocols: vec![EnumValue::from(protocol)],
            ..Default::default()
        };
        let connection = state_v1::ProviderConnection {
            lifecycle: EnumValue::from(v1alpha1::ProviderConnectionLifecycle::Active),
            bindings: vec![state_v1::BindingState {
                lifecycle: EnumValue::from(v1alpha1::CredentialBindingLifecycle::Active),
                binding: MessageField::some(v1alpha1::CredentialBinding {
                    configuration: MessageField::some(v1alpha1::CredentialBindingConfiguration {
                        authentication: Some(
                            v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(Box::new(
                                authentication,
                            )),
                        ),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
            }],
            ..Default::default()
        };
        configured_driver_supports_binding(&connection, &configuration)
    };

    for (provider, protocol, reviewed) in [
        ("openai", Protocol::OpenaiResponses, Scheme::BearerToken),
        ("bedrock", Protocol::BedrockConverse, Scheme::BearerToken),
        ("bedrock", Protocol::BedrockModelInvoke, Scheme::BearerToken),
        ("anthropic", Protocol::AnthropicMessages, Scheme::XApiKey),
        ("google-gemini", Protocol::GeminiGenerateContent, Scheme::XGoogApiKey),
        ("openai", Protocol::OpenaiChatCompletions, Scheme::BearerToken),
    ] {
        assert!(supports(provider, protocol, reviewed), "{provider}");
        for scheme in [
            Scheme::BearerToken,
            Scheme::XApiKey,
            Scheme::XGoogApiKey,
            Scheme::HecToken,
            Scheme::CloudflareAiGateway,
        ]
        .into_iter()
        .filter(|scheme| *scheme != reviewed)
        {
            assert!(!supports(provider, protocol, scheme), "{provider} {scheme:?}");
        }
    }
}

#[test]
fn google_protocols_have_no_configured_driver_or_auth_compatibility() {
    let supports = |provider: &str, protocol: Protocol, scheme: Scheme| {
        let authentication = v1alpha1::StoredApiKeyAuthentication {
            authorization: EnumValue::from(scheme),
            ..Default::default()
        };
        let configuration = v1alpha1::ProviderConnectionConfiguration {
            provider: MessageField::some(v1alpha1::ProviderId {
                value: provider.to_owned(),
            }),
            supported_protocols: vec![EnumValue::from(protocol)],
            ..Default::default()
        };
        let connection = state_v1::ProviderConnection {
            lifecycle: EnumValue::from(v1alpha1::ProviderConnectionLifecycle::Active),
            bindings: vec![state_v1::BindingState {
                lifecycle: EnumValue::from(v1alpha1::CredentialBindingLifecycle::Active),
                binding: MessageField::some(v1alpha1::CredentialBinding {
                    configuration: MessageField::some(v1alpha1::CredentialBindingConfiguration {
                        authentication: Some(
                            v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(Box::new(
                                authentication,
                            )),
                        ),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
            }],
            ..Default::default()
        };
        configured_driver_supports_binding(&connection, &configuration)
    };

    for protocol in [Protocol::GoogleGenerateContent, Protocol::GoogleRawPredict] {
        for scheme in [Scheme::BearerToken, Scheme::XApiKey, Scheme::XGoogApiKey] {
            assert!(!supports("google", protocol, scheme), "{protocol:?} {scheme:?}");
        }
    }
}

#[test]
fn google_protocols_refuse_authoring_auth_modes_without_platform_key_fallback() {
    let authoring_modes = [
        (
            "passthrough",
            AuthenticationMethod::Passthrough(Box::default()),
            Some(v1alpha1::credential_binding_configuration::Authentication::Gateway(
                Box::new(v1alpha1::GatewayAuthentication {
                    authorization: Some(EnumValue::from(Scheme::XGoogApiKey)),
                    mode: Some(v1alpha1::gateway_authentication::Mode::Passthrough(Box::default())),
                }),
            )),
        ),
        ("subscription", AuthenticationMethod::Subscription(Box::default()), None),
        (
            "no-authentication",
            AuthenticationMethod::NoAuthentication(Box::default()),
            Some(v1alpha1::credential_binding_configuration::Authentication::Gateway(
                Box::new(v1alpha1::GatewayAuthentication {
                    authorization: Some(EnumValue::from(Scheme::XGoogApiKey)),
                    mode: Some(v1alpha1::gateway_authentication::Mode::NoAuthentication(Box::default())),
                }),
            )),
        ),
        (
            "federation",
            AuthenticationMethod::Federation(Box::new(ProviderFederationConfiguration {
                target: Some(FederationTarget::Google(Box::default())),
                ..Default::default()
            })),
            None,
        ),
        (
            "managed-oauth2",
            AuthenticationMethod::ManagedOauth2(Box::default()),
            None,
        ),
    ];

    for protocol in [Protocol::GoogleGenerateContent, Protocol::GoogleRawPredict] {
        for (name, method, binding_authentication) in authoring_modes.clone() {
            // Provider-management authentication is an authoring vocabulary.
            // Only a stored API-key CredentialBinding can reach a managed
            // driver today. The other methods have no binding representation,
            // so an absent binding must refuse instead of synthesizing a
            // platform key.
            let _specification = ProviderAuthenticationSpecification { method: Some(method) };
            let configuration = v1alpha1::ProviderConnectionConfiguration {
                provider: MessageField::some(v1alpha1::ProviderId {
                    value: "google".to_owned(),
                }),
                access_scope: EnumValue::from(v1alpha1::ProviderAccessScope::Managed),
                endpoint: MessageField::some(v1alpha1::ProviderEndpoint {
                    endpoint: Some(v1alpha1::provider_endpoint::Endpoint::Network(Box::new(
                        v1alpha1::NetworkEndpoint {
                            base_url: "https://generativelanguage.googleapis.com/v1beta".to_owned(),
                        },
                    ))),
                }),
                allowed_models: vec![v1alpha1::ProviderModelOffering {
                    identifier: MessageField::some(v1alpha1::ProviderModelIdentifier {
                        value: "gemini-2.5-flash".to_owned(),
                    }),
                    ..Default::default()
                }],
                supported_protocols: vec![EnumValue::from(protocol)],
                ..Default::default()
            };
            let binding = binding_authentication.map(|authentication| state_v1::BindingState {
                lifecycle: EnumValue::from(v1alpha1::CredentialBindingLifecycle::Active),
                binding: MessageField::some(v1alpha1::CredentialBinding {
                    configuration: MessageField::some(v1alpha1::CredentialBindingConfiguration {
                        authentication: Some(authentication),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
            });
            let state = ProviderConnectionState::from(state_v1::State {
                state: Some(state_v1::state::State::Present(Box::new(
                    state_v1::ProviderConnection {
                        lifecycle: EnumValue::from(v1alpha1::ProviderConnectionLifecycle::Active),
                        configuration: MessageField::some(configuration.clone()),
                        bindings: binding.into_iter().collect(),
                        ..Default::default()
                    },
                ))),
            });
            assert!(matches!(
                configured_uri(&state, "gemini-2.5-flash", true),
                Err(ModelRequestError::RouteDenied)
            ));
            let state_v1::state::State::Present(connection) = state.state.as_ref().unwrap() else {
                unreachable!();
            };
            assert!(
                !configured_driver_supports_binding(connection, &configuration),
                "Google protocol {protocol:?} unexpectedly admitted {name}"
            );
        }
    }
}

#[test]
fn parses_a_custody_provisioned_route_with_no_material_field() {
    let tenant = KeyPair::new_account().public_key();
    let service_xkey = XKey::new().public_key();
    let credential_id = uuid::Uuid::new_v4();
    let settings = format!(
        r#"
tenant = "{tenant}"
runtime_service = "model-access"
secrets_service_xkey = "{service_xkey}"
history_stream = "PROVIDER_CONNECTIONS"
history_subject_prefix = "providers.events"
connection_id = "connection-1"
binding_id = "binding-1"
connection_sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
binding_sha256 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
secret_ref = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
credential_owner = "model-owner"
credential_id = "{credential_id}"
model = "pinned-model"
"#
    );
    assert!(toml::from_str::<Settings>(&format!("{settings}\napi_key = \"fixture\"")).is_err());
    let settings: Settings = toml::from_str(&settings).unwrap();
    let (route, _, config) = settings.authority().unwrap();
    assert_eq!(route.tenant.as_str(), tenant);
    assert_eq!(route.connection_id.as_str(), "connection-1");
    assert_eq!(route.model, "pinned-model");
    assert_eq!(config.service_xkey().public_key(), service_xkey);
}

#[test]
fn registration_preview_requires_the_target_connection_and_responses_protocol() {
    let command = RegisterProviderConnection::try_from(v1alpha1::RegisterProviderConnection {
        registration: crate::test_registration::registration().into(),
    })
    .unwrap();
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let route = |id: &str| {
        let connection_id = ProviderConnectionId::parse(id).unwrap();
        Route {
            tenant: tenant.clone(),
            binding: ModelCredentialBinding::new(
                tenant.clone(),
                connection_id.clone(),
                CredentialBindingId::parse("binding-1").unwrap(),
            ),
            connection_id,
            model: "gpt-4.1".into(),
        }
    };
    assert!(matches!(
        route("other").preview_registration(&command),
        Err(PendingRouteError::ConnectionMismatch)
    ));
    let target = route("connection-1");
    let pending = target.preview_registration(&command).unwrap();
    // A valid Chat Completions registration cannot back a Responses route.
    assert!(matches!(
        configured_responses_uri(&pending, &target.model),
        Err(ModelRequestError::RouteDenied)
    ));
}

#[test]
fn response_media_types_are_protocol_specific_and_parameter_tolerant() {
    let mut headers = HeaderMap::new();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    assert!(content_type_is(&headers, "text/event-stream"));
    assert!(!content_type_is(&headers, "application/json"));

    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    assert!(content_type_is(&headers, "application/json"));
    assert!(!content_type_is(&headers, "text/event-stream"));
}

#[test]
fn gemini_stream_responses_require_event_stream_content_type() {
    assert_eq!(
        expected_response_content_type(v1alpha1::ProviderProtocol::GeminiGenerateContent),
        "text/event-stream"
    );
}

#[test]
fn rejects_gemini_stream_parts_that_are_not_plain_reply_text() {
    for event in [
        r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"ok","functionCall":{"name":"delete"}}]}}]}"#,
        r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"ok","thought":true}]}}]}"#,
        r#"{"promptFeedback":{"blockReason":"SAFETY"},"candidates":[{"finishReason":"STOP"}]}"#,
    ] {
        let mut validators =
            ResponseValidators::new(v1alpha1::ProviderProtocol::GeminiGenerateContent, "gemini-2.5-flash");
        assert!(
            matches!(
                validators.push(format!("data: {event}\n\n").as_bytes()),
                Err(ModelRequestError::InvalidProviderResponse)
            ),
            "{event}"
        );
    }
}

#[test]
fn accepts_a_valid_gemini_stream_through_gateway_response_validators() {
    let body = concat!(
        ": keepalive\n\n",
        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"hi\"}]}}]}\n\n",
        "data: {\"candidates\":[{\"finishReason\":\"STOP\"}]}\n\n"
    );
    let mut validators = ResponseValidators::new(v1alpha1::ProviderProtocol::GeminiGenerateContent, "gemini-2.5-flash");
    for chunk in body.as_bytes().chunks(11) {
        validators.push(chunk).unwrap();
    }
    validators.finish().unwrap();
}

#[test]
fn registration_preview_names_the_refused_authentication_before_any_custody_read() {
    let gateway = |mode| {
        Authentication::Gateway(Box::new(v1alpha1::GatewayAuthentication {
            authorization: None,
            mode: Some(mode),
        }))
    };
    let cases = [
        (
            RefusedAuthenticationError::DeploymentNoCredential,
            v1alpha1::ProviderAccessScope::Managed,
            Authentication::DeploymentNoCredential(Box::default()),
        ),
        (
            RefusedAuthenticationError::GatewayPassthrough,
            v1alpha1::ProviderAccessScope::GatewayOnly,
            gateway(Mode::Passthrough(Box::default())),
        ),
        (
            RefusedAuthenticationError::GatewayNoAuthentication,
            v1alpha1::ProviderAccessScope::GatewayOnly,
            gateway(Mode::NoAuthentication(Box::default())),
        ),
    ];
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let connection_id = ProviderConnectionId::parse("connection-1").unwrap();
    let route = Route {
        tenant: tenant.clone(),
        binding: ModelCredentialBinding::new(
            tenant,
            connection_id.clone(),
            CredentialBindingId::parse("binding-1").unwrap(),
        ),
        connection_id,
        model: "gpt-4.1".into(),
    };

    for (refusal, scope, authentication) in cases {
        let mut configuration = crate::test_registration::configuration();
        configuration.access_scope = EnumValue::from(scope);
        if refusal == RefusedAuthenticationError::DeploymentNoCredential {
            configuration.endpoint = MessageField::some(v1alpha1::ProviderEndpoint {
                endpoint: Some(v1alpha1::provider_endpoint::Endpoint::DeploymentLocal(Box::new(
                    v1alpha1::DeploymentLocalEndpoint {
                        endpoint_id: "local-model".to_owned(),
                    },
                ))),
            });
        }
        let mut registration = crate::test_registration::registration_with_configuration(configuration);
        let mut binding = crate::test_registration::binding();
        let mut binding_configuration = crate::test_registration::binding_configuration();
        binding_configuration.authentication = Some(authentication);
        binding.configuration_bytes = binding_configuration.encode_to_vec();
        binding.configuration_digest =
            MessageField::some(crate::test_registration::digest_for(&binding.configuration_bytes));
        binding.configuration = MessageField::some(binding_configuration);
        registration.initial_binding = MessageField::some(binding);
        let command = RegisterProviderConnection::try_from(v1alpha1::RegisterProviderConnection {
            registration: registration.into(),
        })
        .unwrap();

        assert!(
            matches!(
                route.preview_registration(&command),
                Err(PendingRouteError::RefusedAuthentication(actual)) if actual == refusal
            ),
            "{refusal:?}"
        );
    }
}
