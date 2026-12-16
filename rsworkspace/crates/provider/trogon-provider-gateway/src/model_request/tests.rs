use buffa::{EnumValue, MessageField};
use nkeys::{KeyPair, XKey};
use trogon_nats::Location;

use super::*;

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
fn requires_nats_tls_and_an_authenticated_workload() {
    let anonymous = NatsConfig::from_url("nats://nats.example");
    assert!(matches!(
        validate_nats_security(&anonymous),
        Err(ModelRequestError::NatsSecurity)
    ));

    let authenticated = NatsConfig::new(
        vec!["nats://nats.example".to_owned()],
        NatsAuth::Credentials(Location::parse("/example/workload.creds").unwrap()),
    );
    assert!(validate_nats_security(&authenticated).is_ok());
    assert!(matches!(
        validate_nats_security(&authenticated.with_tls(NatsTls::Disabled)),
        Err(ModelRequestError::NatsSecurity)
    ));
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
                    access_scope: EnumValue::from(v1alpha1::ProviderAccessScope::Managed),
                    endpoint: MessageField::some(v1alpha1::ProviderEndpoint {
                        endpoint: Some(v1alpha1::provider_endpoint::Endpoint::Network(Box::new(
                            v1alpha1::NetworkEndpoint {
                                base_url: "https://provider.example/v1".to_owned(),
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
        "https://provider.example/v1/responses".parse::<Uri>().unwrap()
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
