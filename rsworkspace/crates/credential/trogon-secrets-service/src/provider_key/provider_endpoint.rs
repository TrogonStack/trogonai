//! The deployment chooses a reviewed endpoint. A caller cannot supply a release host.
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
pub enum ProviderEndpoint {
    #[default]
    #[serde(rename = "openai")]
    #[value(name = "openai")]
    OpenAi,
    /// The regional Nova Micro model is available directly in Northern Virginia.
    #[serde(rename = "bedrock-us-east-1")]
    #[value(name = "bedrock-us-east-1")]
    BedrockUsEast1,
}

impl ProviderEndpoint {
    pub(super) fn provider_id(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::BedrockUsEast1 => "bedrock",
        }
    }

    pub(super) fn release_policy(
        self,
        key: &trogon_credential_domain::CredentialKey,
    ) -> crate::release_policy_wire::ReleasePolicyWire {
        crate::release_policy_wire::ReleasePolicyWire::for_static_bearer(
            key,
            self.host(),
            vec!["model-access".to_owned(), "model-validator".to_owned()],
        )
    }

    pub(crate) fn host(self) -> &'static str {
        match self {
            Self::OpenAi => "api.openai.com",
            Self::BedrockUsEast1 => "bedrock-runtime.us-east-1.amazonaws.com",
        }
    }

    pub(super) fn base_url(self) -> String {
        let path = match self {
            Self::OpenAi => "/v1",
            Self::BedrockUsEast1 => "",
        };
        format!("https://{}{path}", self.host())
    }
}
