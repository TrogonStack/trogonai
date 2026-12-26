//! Turn one deployment approval into the exact registration admitted by the decider.

use crate::model_request::Route;
pub(super) use trogon_model_access::provider_connection::validator::Endpoint;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use buffa::{Message, MessageField};
use serde::Deserialize;
use std::collections::HashSet;
use trogon_credential_domain::CredentialOwnerId;
use trogon_identity_types::SubjectPrincipal;
use trogon_model_access::provider_connection::{
    commands::domain::{CredentialBindingId, ProviderConnectionId},
    credential_release::ModelCredentialBinding,
};
use trogon_model_access::provider_connection::{
    commands::{RegisterProviderConnection, domain::Sha256Digest},
    validator::ApprovedModel,
};
use trogon_secrets_client::TenantAccount;
use trogonai_proto::agents::agents::v1alpha1::{Digest, ModelVersionRef};
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::model_access::provider_connections::v1alpha1 as wire;

use crate::{connection_status::valid_scope, model_request::digest, settings_rpc::SettingsError};

#[derive(Deserialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Approval {
    pub(super) tenant: String,
    pub(super) person: String,
    pub(super) project: String,
    pub(super) connection_id: String,
    pub(super) binding_id: String,
    pub(super) secret_ref: String,
    pub(super) served_model: String,
    #[serde(default)]
    pub(super) endpoint: Endpoint,
    pub(super) display_name: Option<String>,
    pub(super) catalog_model_id: String,
    pub(super) catalog_version: String,
    pub(super) catalog_definition_sha256: String,
}

pub(super) fn valid_reference(reference: &str) -> bool {
    reference.len() == 43 && URL_SAFE_NO_PAD.decode_slice(reference, &mut [0; 32]).ok() == Some(32)
}

pub(super) fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 256 && !name.chars().any(char::is_control)
}

impl Approval {
    pub(super) fn validate_all(rows: &[Self]) -> Result<(), SettingsError> {
        let mut scopes = HashSet::new();
        for row in rows {
            row.validate()?;
            if !scopes.insert((&row.tenant, &row.person, &row.connection_id)) {
                return Err(SettingsError::Policy);
            }
        }
        Ok(())
    }

    pub(super) fn route(&self, tenant: &TenantAccount) -> Result<Route, SettingsError> {
        let connection_id = ProviderConnectionId::parse(&self.connection_id).map_err(|_| SettingsError::Policy)?;
        let binding_id = CredentialBindingId::parse(&self.binding_id).map_err(|_| SettingsError::Policy)?;
        Ok(Route {
            tenant: tenant.clone(),
            binding: ModelCredentialBinding::new(tenant.clone(), connection_id.clone(), binding_id),
            connection_id,
            model: self.served_model.clone(),
        })
    }

    pub(super) fn validate(&self) -> Result<(), SettingsError> {
        self.checked_digest().map(drop)
    }

    fn checked_digest(&self) -> Result<Sha256Digest, SettingsError> {
        TenantAccount::parse(&self.tenant).map_err(|_| SettingsError::Policy)?;
        SubjectPrincipal::from_tokens("person", &self.person).map_err(|_| SettingsError::Policy)?;
        CredentialOwnerId::new(&self.project).map_err(|_| SettingsError::Policy)?;
        if !valid_scope(&self.project, &self.connection_id)
            || !valid_scope(&self.project, &self.binding_id)
            || !(1..=256).contains(&self.served_model.len())
            || self.display_name.as_ref().is_some_and(|name| !valid_name(name))
            || !valid_reference(&self.secret_ref)
        {
            return Err(SettingsError::Policy);
        }
        let pin =
            digest(&self.catalog_definition_sha256, "catalog_definition_sha256").map_err(|_| SettingsError::Policy)?;
        self.model(pin.clone())?;
        Ok(pin)
    }

    pub(super) fn approved_model(&self) -> Result<ApprovedModel, SettingsError> {
        self.model(
            digest(&self.catalog_definition_sha256, "catalog_definition_sha256").map_err(|_| SettingsError::Policy)?,
        )
    }

    fn model(&self, pin: Sha256Digest) -> Result<ApprovedModel, SettingsError> {
        if self.endpoint == Endpoint::GoogleVertex {
            return ApprovedModel::google_vertex(
                self.served_model.clone(),
                self.catalog_model_id.clone(),
                self.catalog_version.clone(),
                pin,
            )
            .map_err(|_| SettingsError::Policy);
        }
        if let Some(region) = self.endpoint.region() {
            let approve = if self.endpoint == Endpoint::BedrockEastInvokeModel {
                ApprovedModel::bedrock_invoke_model
            } else {
                ApprovedModel::bedrock
            };
            return approve(
                region,
                self.served_model.clone(),
                self.catalog_model_id.clone(),
                self.catalog_version.clone(),
                pin,
            )
            .map_err(|_| SettingsError::Policy);
        }
        if self.endpoint == Endpoint::AnthropicMessages {
            return ApprovedModel::anthropic(
                self.served_model.clone(),
                self.catalog_model_id.clone(),
                self.catalog_version.clone(),
                pin,
            )
            .map_err(|_| SettingsError::Policy);
        }
        if self.endpoint == Endpoint::GoogleGemini {
            return ApprovedModel::google_gemini(
                self.served_model.clone(),
                self.catalog_model_id.clone(),
                self.catalog_version.clone(),
                pin,
            )
            .map_err(|_| SettingsError::Policy);
        }
        if self.endpoint == Endpoint::OpenAiChatCompletions {
            return ApprovedModel::openai_chat(
                self.served_model.clone(),
                self.catalog_model_id.clone(),
                self.catalog_version.clone(),
                pin,
                trogon_model_access::provider_connection::chat_completions::OutputLimitField::MaxCompletionTokens,
            )
            .map_err(|_| SettingsError::Policy);
        }
        ApprovedModel::new(
            self.served_model.clone(),
            self.catalog_model_id.clone(),
            self.catalog_version.clone(),
            pin,
        )
        .map_err(|_| SettingsError::Policy)
    }

    pub(super) fn command(&self) -> Result<RegisterProviderConnection, SettingsError> {
        let configuration = self.configuration(self.checked_digest()?);
        let configuration_bytes = configuration.encode_to_vec();
        let registration = wire::ProviderConnectionRegistration {
            id: MessageField::some(wire::ProviderConnectionId {
                value: self.connection_id.clone(),
            }),
            configuration: MessageField::some(configuration),
            configuration_digest: wire_digest(Sha256Digest::of(&configuration_bytes)).into(),
            configuration_bytes,
            initial_binding: MessageField::some(self.binding()),
            profile: MessageField::some(wire::ProviderConnectionProfile {
                display_name: Some(
                    if self.endpoint == Endpoint::OpenAi {
                        "OpenAI"
                    } else if self.endpoint == Endpoint::OpenAiChatCompletions {
                        "OpenAI Chat Completions"
                    } else if self.endpoint == Endpoint::AnthropicMessages {
                        "Anthropic"
                    } else if self.endpoint == Endpoint::GoogleGemini {
                        "Google Gemini"
                    } else if self.endpoint == Endpoint::GoogleVertex {
                        "Google Vertex"
                    } else {
                        "Amazon Bedrock"
                    }
                    .into(),
                ),
                description: None,
            }),
            routing_policy: MessageField::some(wire::ProviderRoutingPolicy {
                preference: 0,
                eligibility: wire::ProviderRoutingEligibility::Enabled.into(),
            }),
        };
        RegisterProviderConnection::try_from(wire::RegisterProviderConnection {
            registration: MessageField::some(registration),
        })
        .map_err(|_| SettingsError::Policy)
    }

    fn configuration(&self, pin: Sha256Digest) -> wire::ProviderConnectionConfiguration {
        let offering = wire::ProviderModelOffering {
            identifier: MessageField::some(wire::ProviderModelIdentifier {
                value: self.served_model.clone(),
            }),
            catalog_pin: MessageField::some(wire::CatalogModelPin {
                version_ref: MessageField::some(ModelVersionRef {
                    model_id: self.catalog_model_id.clone(),
                    version: self.catalog_version.clone(),
                }),
                definition_digest: wire_digest(pin).into(),
            }),
            provider_revision: None,
        };
        wire::ProviderConnectionConfiguration {
            parent: MessageField::some(NodeId {
                value: self.project.clone(),
            }),
            provider: MessageField::some(wire::ProviderId {
                value: self.endpoint.provider_id().into(),
            }),
            endpoint: MessageField::some(wire::ProviderEndpoint {
                endpoint: Some(wire::provider_endpoint::Endpoint::Network(Box::new(
                    wire::NetworkEndpoint {
                        base_url: self.endpoint.base_url().into(),
                    },
                ))),
            }),
            access_scope: wire::ProviderAccessScope::Managed.into(),
            allowed_models: vec![offering],
            supported_protocols: vec![self.endpoint.protocol().into()],
            provider_subject: MessageField::none(),
            open_ai_output_limit_field: (self.endpoint == Endpoint::OpenAiChatCompletions)
                .then_some(wire::OpenAiOutputLimitField::MaxCompletionTokens.into()),
            contract_version: "1".into(),
        }
    }

    fn binding(&self) -> wire::CredentialBinding {
        let auth = wire::StoredApiKeyAuthentication {
            secret_ref: MessageField::some(wire::SecretRef {
                value: self.secret_ref.clone(),
            }),
            authorization: match self.endpoint {
                Endpoint::AnthropicMessages => wire::AuthorizationScheme::XApiKey,
                Endpoint::GoogleGemini => wire::AuthorizationScheme::XGoogApiKey,
                Endpoint::GoogleVertex => wire::AuthorizationScheme::BearerToken,
                Endpoint::OpenAi
                | Endpoint::OpenAiChatCompletions
                | Endpoint::BedrockEast
                | Endpoint::BedrockEastInvokeModel => wire::AuthorizationScheme::BearerToken,
            }
            .into(),
        };
        let configuration = wire::CredentialBindingConfiguration {
            contract_version: "1".into(),
            authentication: Some(wire::credential_binding_configuration::Authentication::StoredApiKey(
                Box::new(auth),
            )),
        };
        let configuration_bytes = configuration.encode_to_vec();
        wire::CredentialBinding {
            id: MessageField::some(wire::CredentialBindingId {
                value: self.binding_id.clone(),
            }),
            configuration: MessageField::some(configuration),
            configuration_digest: wire_digest(Sha256Digest::of(&configuration_bytes)).into(),
            configuration_bytes,
        }
    }
}

fn wire_digest(pin: Sha256Digest) -> Digest {
    Digest {
        algorithm: "sha256".into(),
        value: pin.as_bytes().to_vec(),
    }
}

#[cfg(test)]
mod tests;
