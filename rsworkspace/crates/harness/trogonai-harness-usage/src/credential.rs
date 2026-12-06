//! Which sign-in `/usage` reads with, and why there is none.

use trogonai_harness_auth::credentials::SelectedCredential;
use trogonai_harness_types::config::CredentialSource;
use trogonai_harness_types::gateway::Credential as Bearer;

use crate::report::Scope;

/// The sign-in usage is read with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credential {
    /// Whose usage this is.
    pub scope: Scope,
    /// The token sent as the bearer.
    pub bearer: Bearer,
    /// The AI Gateway team, required for [`Scope::Member`].
    pub team: Option<String>,
    /// Stable per person: the trogonai-agent login account, the provider account, or the
    /// API key itself. Only its hash reaches the disk.
    pub subject: String,
    /// For [`Scope::Codex`] and [`Scope::Grok`]: the provider account the plan
    /// belongs to.
    pub account_id: Option<String>,
    /// Who the numbers belong to, shown in the heading. Never a secret.
    pub label: String,
}

impl Credential {
    /// The usage sign-in for a loaded credential, or `None` when its source
    /// has no usage `/usage` can read.
    #[must_use]
    pub fn from_selected(selected: &SelectedCredential) -> Option<Self> {
        let token = selected.token.expose();
        if token.is_empty() {
            return None;
        }
        let bearer = selected.token.clone();
        let account = selected.account_id().map(str::to_owned);
        Some(match selected.source {
            CredentialSource::TrogonaiLogin => {
                let team = selected.gateway_team().map(str::to_owned);
                Self {
                    scope: Scope::Member,
                    bearer,
                    subject: account.or_else(|| team.clone()).unwrap_or_default(),
                    label: format!(
                        "{} (trogonai-agent login)",
                        selected.team_slug.as_deref().or(team.as_deref()).unwrap_or("no team")
                    ),
                    team,
                    account_id: None,
                }
            }
            CredentialSource::StoredKey | CredentialSource::AiGatewayApiKey => Self {
                scope: Scope::ApiKey,
                bearer,
                team: None,
                subject: token.to_owned(),
                account_id: None,
                label: if selected.source == CredentialSource::AiGatewayApiKey {
                    "API key (AI_GATEWAY_API_KEY)"
                } else {
                    "API key (stored)"
                }
                .to_owned(),
            },
            CredentialSource::ChatgptSubscription => Self {
                scope: Scope::Codex,
                bearer,
                team: None,
                subject: account.clone().unwrap_or_else(|| token.to_owned()),
                account_id: account,
                label: "codex (ChatGPT)".to_owned(),
            },
            CredentialSource::GrokSubscription => Self {
                scope: Scope::Grok,
                bearer,
                team: None,
                subject: account.clone().unwrap_or_else(|| token.to_owned()),
                account_id: account,
                label: "grok (xAI)".to_owned(),
            },
            CredentialSource::VercelOidcToken | CredentialSource::HostManaged | CredentialSource::Configured => {
                return None;
            }
        })
    }
}

/// Why usage cannot be shown at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unavailable {
    /// Not signed in to AI Gateway, or not signed in at all.
    NoGatewaySignIn,
    /// trogonai-agent login without a team.
    NoTeam,
    /// Signed in to a provider whose usage `/usage` cannot show yet.
    UnsupportedProvider,
    /// The provider's sign-in has expired; it renews on the next message.
    RefreshNeeded,
}

impl Unavailable {
    /// The name the JSON output uses.
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::NoGatewaySignIn => "no_gateway_sign_in",
            Self::NoTeam => "no_team",
            Self::UnsupportedProvider => "unsupported_provider",
            Self::RefreshNeeded => "refresh_needed",
        }
    }

    /// Why no usable credential was found, given the source of the one that
    /// was, if any.
    #[must_use]
    pub const fn missing(source: Option<CredentialSource>) -> Self {
        match source {
            None
            | Some(CredentialSource::TrogonaiLogin | CredentialSource::StoredKey | CredentialSource::AiGatewayApiKey) => {
                Self::NoGatewaySignIn
            }
            Some(CredentialSource::ChatgptSubscription | CredentialSource::GrokSubscription) => Self::RefreshNeeded,
            Some(CredentialSource::VercelOidcToken | CredentialSource::HostManaged | CredentialSource::Configured) => {
                Self::UnsupportedProvider
            }
        }
    }
}

#[cfg(test)]
mod tests;
