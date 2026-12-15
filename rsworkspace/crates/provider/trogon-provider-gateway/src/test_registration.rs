//! Shared registration fixture for the domain and signed-in Console tests.
use buffa::{EnumValue, Message, MessageField};
use sha2::Digest as _;
use trogonai_proto::agents::agents::v1alpha1::{Digest, ModelVersionRef};
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::model_access::provider_connections::v1alpha1;

pub(crate) fn digest_for(bytes: &[u8]) -> Digest {
    Digest {
        algorithm: "sha256".to_owned(),
        value: sha2::Sha256::digest(bytes).to_vec(),
    }
}

pub(crate) fn configuration() -> v1alpha1::ProviderConnectionConfiguration {
    let catalog_pin = v1alpha1::CatalogModelPin {
        version_ref: MessageField::some(ModelVersionRef {
            model_id: "gpt-4.1".to_owned(),
            version: "1".to_owned(),
        }),
        definition_digest: MessageField::some(digest_for(b"catalog definition")),
    };
    let model = v1alpha1::ProviderModelOffering {
        identifier: MessageField::some(v1alpha1::ProviderModelIdentifier {
            value: "gpt-4.1".to_owned(),
        }),
        catalog_pin: MessageField::some(catalog_pin),
        provider_revision: None,
    };
    v1alpha1::ProviderConnectionConfiguration {
        parent: MessageField::some(NodeId {
            value: "node_1".to_owned(),
        }),
        provider: MessageField::some(v1alpha1::ProviderId {
            value: "openai".to_owned(),
        }),
        endpoint: MessageField::some(v1alpha1::ProviderEndpoint {
            endpoint: Some(v1alpha1::provider_endpoint::Endpoint::Network(Box::new(
                v1alpha1::NetworkEndpoint {
                    base_url: "https://api.openai.com/v1".to_owned(),
                },
            ))),
        }),
        access_scope: EnumValue::from(v1alpha1::ProviderAccessScope::Managed),
        allowed_models: vec![model],
        supported_protocols: vec![EnumValue::from(v1alpha1::ProviderProtocol::OpenaiChatCompletions)],
        provider_subject: MessageField::some(v1alpha1::ProviderSubjectFingerprint {
            value: "provider-subject-1".to_owned(),
        }),
        open_ai_output_limit_field: None,
        contract_version: "1".to_owned(),
    }
}

pub(crate) fn binding_configuration() -> v1alpha1::CredentialBindingConfiguration {
    v1alpha1::CredentialBindingConfiguration {
        contract_version: "1".to_owned(),
        authentication: Some(
            v1alpha1::credential_binding_configuration::Authentication::StoredApiKey(Box::new(
                v1alpha1::StoredApiKeyAuthentication {
                    secret_ref: MessageField::some(v1alpha1::SecretRef {
                        value: "secret://providers/openai/binding-1".to_owned(),
                    }),
                    authorization: EnumValue::from(v1alpha1::AuthorizationScheme::BearerToken),
                },
            )),
        ),
    }
}

pub(crate) fn binding() -> v1alpha1::CredentialBinding {
    let configuration = binding_configuration();
    let configuration_bytes = configuration.encode_to_vec();
    v1alpha1::CredentialBinding {
        id: MessageField::some(v1alpha1::CredentialBindingId {
            value: "binding-1".to_owned(),
        }),
        configuration: MessageField::some(configuration),
        configuration_digest: MessageField::some(digest_for(&configuration_bytes)),
        configuration_bytes,
    }
}

pub(crate) fn registration() -> v1alpha1::ProviderConnectionRegistration {
    registration_with_configuration(configuration())
}

pub(crate) fn registration_with_configuration(
    configuration: v1alpha1::ProviderConnectionConfiguration,
) -> v1alpha1::ProviderConnectionRegistration {
    let configuration_bytes = configuration.encode_to_vec();
    v1alpha1::ProviderConnectionRegistration {
        id: MessageField::some(v1alpha1::ProviderConnectionId {
            value: "connection-1".to_owned(),
        }),
        configuration: MessageField::some(configuration),
        configuration_digest: MessageField::some(digest_for(&configuration_bytes)),
        initial_binding: MessageField::some(binding()),
        profile: MessageField::some(v1alpha1::ProviderConnectionProfile {
            display_name: Some("OpenAI".to_owned()),
            description: Some("Production".to_owned()),
        }),
        routing_policy: MessageField::some(v1alpha1::ProviderRoutingPolicy {
            preference: 0,
            eligibility: EnumValue::from(v1alpha1::ProviderRoutingEligibility::Enabled),
        }),
        configuration_bytes,
    }
}
