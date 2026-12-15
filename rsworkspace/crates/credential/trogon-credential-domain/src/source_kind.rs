use std::fmt;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum SourceKind {
    Datadog,
    Discord,
    GitHub,
    Gitlab,
    GooglePubSub,
    Incidentio,
    Linear,
    LiveKit,
    MicrosoftGraph,
    ModelProvider,
    Notion,
    OpenAi,
    Plaid,
    Sentry,
    Slack,
    Telegram,
    Twitter,
    Webhook,
    Zoom,
}

impl SourceKind {
    pub const ALL: [Self; 19] = [
        Self::Datadog,
        Self::Discord,
        Self::GitHub,
        Self::Gitlab,
        Self::GooglePubSub,
        Self::Incidentio,
        Self::Linear,
        Self::LiveKit,
        Self::MicrosoftGraph,
        Self::ModelProvider,
        Self::Notion,
        Self::OpenAi,
        Self::Plaid,
        Self::Sentry,
        Self::Slack,
        Self::Telegram,
        Self::Twitter,
        Self::Webhook,
        Self::Zoom,
    ];

    /// These sources belong exclusively to provider custody and release.
    pub const fn is_model_provider(self) -> bool {
        matches!(self, Self::OpenAi | Self::ModelProvider)
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|source| source.as_str() == value)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Datadog => "datadog",
            Self::Discord => "discord",
            Self::GitHub => "github",
            Self::Gitlab => "gitlab",
            Self::GooglePubSub => "google_pubsub",
            Self::Incidentio => "incidentio",
            Self::Linear => "linear",
            Self::LiveKit => "livekit",
            Self::MicrosoftGraph => "microsoft_graph",
            Self::ModelProvider => "model_provider",
            Self::Notion => "notion",
            Self::OpenAi => "openai",
            Self::Plaid => "plaid",
            Self::Sentry => "sentry",
            Self::Slack => "slack",
            Self::Telegram => "telegram",
            Self::Twitter => "twitter",
            Self::Webhook => "webhook",
            Self::Zoom => "zoom",
        }
    }
}

impl fmt::Display for SourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests;
