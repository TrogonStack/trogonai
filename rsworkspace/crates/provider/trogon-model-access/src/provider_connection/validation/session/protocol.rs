use super::super::issuer::is_dated_model;
use super::ProviderProtocol;

/// Wire format selected by the model owner and pinned before Session admission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersonalProtocol {
    Responses,
    Messages,
}

impl PersonalProtocol {
    pub(super) fn protocol(self) -> ProviderProtocol {
        match self {
            Self::Responses => ProviderProtocol::OpenaiResponses,
            Self::Messages => ProviderProtocol::AnthropicMessages,
        }
    }

    pub(super) fn valid_model(self, model: &str) -> bool {
        match self {
            Self::Responses => is_dated_model(model) && model.len() <= 512,
            Self::Messages => crate::provider_connection::messages::valid_model(model),
        }
    }

    pub(super) fn path(self) -> &'static str {
        match self {
            Self::Responses => "/v1/responses",
            Self::Messages => "/v1/messages",
        }
    }

    pub(super) fn proof_profile(self, streaming: bool) -> String {
        let mode = if streaming { "streaming" } else { "non-streaming" };
        let path = self.path();
        match self {
            Self::Responses => format!("OPENAI_OAUTH_RESPONSES\0POST\0{path}\0{mode}\0"),
            Self::Messages => {
                let version = super::constants::ANTHROPIC_VERSION;
                format!("ANTHROPIC_OAUTH_MESSAGES\0POST\0{path}\0{version}\0{mode}\0")
            }
        }
    }
}
