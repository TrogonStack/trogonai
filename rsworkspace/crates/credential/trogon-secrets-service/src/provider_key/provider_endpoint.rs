//! The deployment chooses a reviewed endpoint. A caller cannot supply a release host.
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
pub enum ProviderEndpoint {
    #[default]
    #[serde(rename = "openai")]
    #[value(name = "openai")]
    OpenAi,
    /// The reviewed regional Nova model catalog is available directly in Northern Virginia.
    #[serde(rename = "bedrock-us-east-1")]
    #[value(name = "bedrock-us-east-1")]
    BedrockUsEast1,
    /// Anthropic Messages over the reviewed public API endpoint.
    #[serde(rename = "anthropic-messages")]
    #[value(name = "anthropic-messages")]
    AnthropicMessages,
    /// Gemini generateContent over the reviewed public Generative Language endpoint.
    #[serde(rename = "google-gemini")]
    #[value(name = "google-gemini")]
    GoogleGemini,
    /// Gemini generateContent over the reviewed staging Vertex regional endpoint.
    #[serde(rename = "google-vertex")]
    #[value(name = "google-vertex")]
    GoogleVertex,
}

impl ProviderEndpoint {
    pub(super) fn provider_id(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::BedrockUsEast1 => "bedrock",
            Self::AnthropicMessages => "anthropic",
            Self::GoogleGemini => "google-gemini",
            Self::GoogleVertex => "google-vertex",
        }
    }

    pub(super) fn release_policy(
        self,
        key: &trogon_credential_domain::CredentialKey,
    ) -> crate::release_policy_wire::ReleasePolicyWire {
        let runtime_services = vec!["model-access".to_owned(), "model-validator".to_owned()];
        match self {
            Self::AnthropicMessages | Self::GoogleGemini => {
                crate::release_policy_wire::ReleasePolicyWire::for_static_header(
                    key,
                    self.host(),
                    runtime_services,
                    if self == Self::AnthropicMessages {
                        "x-api-key"
                    } else {
                        "x-goog-api-key"
                    },
                )
            }
            Self::OpenAi | Self::BedrockUsEast1 => {
                crate::release_policy_wire::ReleasePolicyWire::for_static_bearer(key, self.host(), runtime_services)
            }
            Self::GoogleVertex => {
                crate::release_policy_wire::ReleasePolicyWire::for_static_bearer(key, self.host(), runtime_services)
            }
        }
    }

    #[cfg(test)]
    pub(super) fn release_header(self) -> &'static str {
        match self {
            Self::AnthropicMessages => "x-api-key",
            Self::GoogleGemini => "x-goog-api-key",
            Self::OpenAi | Self::BedrockUsEast1 | Self::GoogleVertex => "authorization",
        }
    }

    pub(crate) fn host(self) -> &'static str {
        match self {
            Self::OpenAi => "api.openai.com",
            Self::BedrockUsEast1 => "bedrock-runtime.us-east-1.amazonaws.com",
            Self::AnthropicMessages => "api.anthropic.com",
            Self::GoogleGemini => "generativelanguage.googleapis.com",
            Self::GoogleVertex => "us-central1-aiplatform.googleapis.com",
        }
    }

    pub(super) fn base_url(self) -> String {
        let path = match self {
            Self::OpenAi => "/v1",
            Self::BedrockUsEast1 | Self::AnthropicMessages => "",
            Self::GoogleGemini => "/v1beta",
            Self::GoogleVertex => "/v1/projects/straw-hat-platform-staging/locations/us-central1/publishers/google",
        };
        format!("https://{}{path}", self.host())
    }
}
