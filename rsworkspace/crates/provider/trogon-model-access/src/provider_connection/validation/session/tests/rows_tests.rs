//! Route admission for each reviewed row, without a Session or custody.

use super::super::super::issuer::tests::registration_for_model;
use super::{
    provider_wire::{ProviderWire, REVIEWED},
    *,
};
use crate::provider_connection::tests::{registered_event, revoked_event};
use crate::test_registration::digest_for;

struct Row {
    registration: v1alpha1::ProviderConnectionRegistration,
    route: ResolvedModelRoute,
    active: ProviderConnectionState,
}

impl Row {
    fn new(endpoint: Endpoint) -> Self {
        Self::with_model(endpoint, ProviderWire(endpoint).model())
    }

    /// Both the connection and the plan agree on `model`, so only the row can refuse it.
    fn with_model(endpoint: Endpoint, model: &str) -> Self {
        Self::with_registration(endpoint, registration_for_model(endpoint, model, "secret-reference"))
    }

    fn with_registration(endpoint: Endpoint, registration: v1alpha1::ProviderConnectionRegistration) -> Self {
        let model = &registration.configuration.allowed_models[0].identifier.value;
        let binding = &registration.initial_binding;
        let route = serde_json::from_value(serde_json::json!({
            "providerModel":{"value":model},
            "protocol":ProviderWire(endpoint).protocol(),
            "catalogPin":registration.configuration.allowed_models[0].catalog_pin.as_option().unwrap(),
            "connectionId":registration.id.as_option().unwrap(),
            "connectionConfigurationDigest":registration.configuration_digest.as_option().unwrap(),
            "credentialBindingId":binding.id.as_option().unwrap(),
            "credentialConfigurationDigest":binding.configuration_digest.as_option().unwrap()
        }))
        .unwrap();
        let active = pending(&registration).evolve(&activated_event(&registration)).unwrap();
        Self {
            registration,
            route,
            active,
        }
    }

    fn admit(&self, route: &ResolvedModelRoute, state: &ProviderConnectionState) -> Option<PrimaryTarget> {
        match match_route("node_1", route, state) {
            Ok(target) => Some(target),
            Err(SessionRouteError::Route) => None,
            Err(error) => panic!("unexpected refusal: {error}"),
        }
    }

    /// The active state after a change that no current command can make on its own.
    fn active_with(&self, change: impl FnOnce(&mut state_v1::ProviderConnection)) -> ProviderConnectionState {
        let mut state = state_v1::State::from(self.active.clone());
        let Some(state_v1::state::State::Present(connection)) = state.state.as_mut() else {
            panic!("the fixture connection is registered");
        };
        change(connection);
        state.into()
    }
}

fn pending(registration: &v1alpha1::ProviderConnectionRegistration) -> ProviderConnectionState {
    ProviderConnectionState::default()
        .evolve(&registered_event(registration))
        .unwrap()
}

#[test]
fn each_reviewed_row_admits_only_its_own_protocol_and_pinned_target() {
    for endpoint in REVIEWED {
        let row = Row::new(endpoint);
        let uri = ProviderWire(endpoint).uri();
        let expected = match endpoint {
            Endpoint::OpenAi => PrimaryTarget::Responses,
            Endpoint::OpenAiChatCompletions => {
                PrimaryTarget::ChatCompletions(uri, chat_completions::OutputLimitField::MaxCompletionTokens)
            }
            Endpoint::AnthropicMessages => PrimaryTarget::AnthropicMessages(uri),
            Endpoint::GoogleGemini => PrimaryTarget::GoogleGemini(uri),
            Endpoint::GoogleVertex => PrimaryTarget::GoogleVertex(uri),
            Endpoint::BedrockEast => PrimaryTarget::Converse(uri),
            Endpoint::BedrockEastInvokeModel => PrimaryTarget::InvokeModel(uri),
        };
        assert!(row.admit(&row.route, &row.active) == Some(expected), "{endpoint:?}");

        // Zero is unspecified and nine is not in the vocabulary.
        for value in 0..=9 {
            let protocol = EnumValue::<ProviderProtocol>::from(value);
            if protocol.as_known() == Some(ProviderWire(endpoint).protocol()) {
                continue;
            }
            let mut route = row.route.clone();
            route.protocol = Some(protocol);
            assert!(row.admit(&route, &row.active).is_none(), "{endpoint:?} {value}");
        }
    }
}

#[test]
fn each_reviewed_row_refuses_a_model_outside_its_review_even_when_the_connection_allows_it() {
    for endpoint in REVIEWED {
        let refused: &[&str] = match endpoint {
            Endpoint::OpenAi | Endpoint::OpenAiChatCompletions => &["gpt-4.1", "claude-sonnet-4-5-20250929"],
            Endpoint::AnthropicMessages => &["claude-sonnet-4-5", "gpt-4.1-2025-04-14"],
            Endpoint::GoogleGemini => &["gemini-", "claude-sonnet-4-5-20250929"],
            Endpoint::GoogleVertex => &["gemini-2.5-pro", "gemini-2.5-flash:rawPredict"],
            Endpoint::BedrockEast | Endpoint::BedrockEastInvokeModel => {
                &["amazon.nova-micro-v1:1", "us.amazon.nova-micro-v1:0"]
            }
        };
        for model in refused {
            let row = Row::with_model(endpoint, model);
            assert!(row.admit(&row.route, &row.active).is_none(), "{endpoint:?} {model}");
        }
        if matches!(endpoint, Endpoint::BedrockEast | Endpoint::BedrockEastInvokeModel) {
            for model in ["amazon.nova-lite-v1:0", "amazon.nova-pro-v1:0"] {
                let row = Row::with_model(endpoint, model);
                assert!(row.admit(&row.route, &row.active).is_some(), "{endpoint:?} {model}");
            }
        }
        // A reviewed model still has to be the one this connection allows.
        let row = Row::new(endpoint);
        let mut route = row.route.clone();
        route.provider_model.get_or_insert_default().value = match endpoint {
            Endpoint::OpenAi | Endpoint::OpenAiChatCompletions => "gpt-4.1-2025-04-15",
            Endpoint::AnthropicMessages => "claude-opus-4-20250514",
            Endpoint::GoogleGemini => "gemini-2.5-pro",
            Endpoint::GoogleVertex => "gemini-2.5-pro",
            Endpoint::BedrockEast | Endpoint::BedrockEastInvokeModel => "amazon.nova-lite-v1:0",
        }
        .into();
        assert!(row.admit(&route, &row.active).is_none(), "{endpoint:?}");
    }
}

#[test]
fn each_reviewed_row_needs_an_active_connection_binding_and_routing_policy() {
    for endpoint in REVIEWED {
        let row = Row::new(endpoint);
        assert!(
            row.admit(&row.route, &pending(&row.registration)).is_none(),
            "{endpoint:?}"
        );
        let disconnected = row.active.clone().evolve(&revoked_event(&row.registration)).unwrap();
        assert!(row.admit(&row.route, &disconnected).is_none(), "{endpoint:?}");
        for lifecycle in [
            v1alpha1::CredentialBindingLifecycle::Revoked,
            v1alpha1::CredentialBindingLifecycle::Draining,
        ] {
            let state = row.active_with(|connection| connection.bindings[0].lifecycle = lifecycle.into());
            assert!(row.admit(&row.route, &state).is_none(), "{endpoint:?} {lifecycle:?}");
        }
        let disabled = row.active_with(|connection| {
            connection.routing_policy.get_or_insert_default().eligibility =
                v1alpha1::ProviderRoutingEligibility::Disabled.into();
        });
        assert!(row.admit(&row.route, &disabled).is_none(), "{endpoint:?}");
    }
}

/// The same OpenAI row with Cloudflare AI Gateway in front of it, for the two ways one
/// stored key can be declared: the upstream OpenAI key, or the gateway token.
fn fronted_by_cloudflare(
    endpoint: Endpoint,
    authorization: v1alpha1::AuthorizationScheme,
) -> v1alpha1::ProviderConnectionRegistration {
    let mut registration = registration_for_model(endpoint, ProviderWire(endpoint).model(), "secret-reference");
    let mut configuration = registration.configuration.take().unwrap();
    configuration.endpoint.get_or_insert_default().endpoint = Some(v1alpha1::provider_endpoint::Endpoint::Network(
        Box::new(v1alpha1::NetworkEndpoint {
            base_url: "https://gateway.ai.cloudflare.com/v1/0123456789abcdef0123456789abcdef/reviewed-gateway/openai"
                .to_owned(),
        }),
    ));
    registration.configuration_bytes = configuration.encode_to_vec();
    registration.configuration_digest = MessageField::some(digest_for(&registration.configuration_bytes));
    registration.configuration = MessageField::some(configuration);

    let mut binding = registration.initial_binding.take().unwrap();
    let mut configuration = binding.configuration.take().unwrap();
    let Some(v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(stored)) =
        configuration.authentication.as_mut()
    else {
        panic!("the fixture uses a stored API key");
    };
    stored.authorization = authorization.into();
    binding.configuration_bytes = configuration.encode_to_vec();
    binding.configuration_digest = MessageField::some(digest_for(&binding.configuration_bytes));
    binding.configuration = MessageField::some(configuration);
    registration.initial_binding = MessageField::some(binding);
    registration
}

#[test]
fn an_openai_row_fronted_by_cloudflare_ai_gateway_is_not_admitted() {
    for endpoint in [Endpoint::OpenAi, Endpoint::OpenAiChatCompletions] {
        for authorization in [
            v1alpha1::AuthorizationScheme::BearerToken,
            v1alpha1::AuthorizationScheme::CloudflareAiGateway,
        ] {
            let row = Row::with_registration(endpoint, fronted_by_cloudflare(endpoint, authorization));
            assert!(
                row.admit(&row.route, &row.active).is_none(),
                "{endpoint:?} {authorization:?}"
            );
        }
    }
}
