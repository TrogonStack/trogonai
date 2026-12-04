//! Pure decisions about switching providers, signing out, and replaying auth.

use trogonai_harness_types::{CredentialSource, ProviderId};

use crate::picker::SourceSet;

/// What switching providers should do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderSwitchDecision {
    /// The target is already active with a ready credential.
    NoChange,
    /// A stream or queued work is still running.
    Busy,
    /// The runtime should prepare the target provider.
    Prepare,
}

/// Why a provider switch was requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderSwitchIntent {
    /// Somebody chose a different provider explicitly.
    Manual,
    /// Sign-in just finished and routing should follow it.
    PostOauth,
}

/// The facts a provider switch decision needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderSwitchFacts {
    /// The provider in use now.
    pub current: ProviderId,
    /// The provider being switched to.
    pub target: ProviderId,
    /// Whether the target already has a credential ready.
    pub target_credential_ready: bool,
    /// Why the switch was requested.
    pub intent: ProviderSwitchIntent,
    /// Whether a model stream is still active.
    pub stream_active: bool,
    /// How many prompts are still queued.
    pub queued_prompts: usize,
}

/// Whether provider work must wait for an active stream or queued prompts.
#[must_use]
pub const fn provider_work_busy(stream_active: bool, queued_prompts: usize) -> bool {
    stream_active || queued_prompts > 0
}

/// What switching providers should do next.
#[must_use]
pub fn decide_provider_switch(facts: ProviderSwitchFacts) -> ProviderSwitchDecision {
    if facts.intent == ProviderSwitchIntent::Manual && facts.current == facts.target && facts.target_credential_ready {
        return ProviderSwitchDecision::NoChange;
    }
    if provider_work_busy(facts.stream_active, facts.queued_prompts) {
        return ProviderSwitchDecision::Busy;
    }
    ProviderSwitchDecision::Prepare
}

/// The facts a logout provider decision needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogoutFacts {
    /// The provider named on the logout request, if any.
    pub requested: Option<ProviderId>,
    /// The provider selected in the UI.
    pub selected: ProviderId,
    /// The credential source currently in use, if any.
    pub active_source: Option<CredentialSource>,
    /// Which sources the machine currently holds.
    pub available_sources: SourceSet,
}

/// Which provider a logout should remove.
#[must_use]
pub fn decide_logout_provider(facts: LogoutFacts) -> ProviderId {
    if let Some(provider) = facts.requested {
        return provider;
    }
    if facts.selected == ProviderId::Grok || facts.active_source == Some(CredentialSource::GrokSubscription) {
        return ProviderId::Grok;
    }
    if facts.selected == ProviderId::Codex || facts.active_source == Some(CredentialSource::ChatgptSubscription) {
        return ProviderId::Codex;
    }
    if facts.active_source == Some(CredentialSource::TrogonaiLogin) {
        return ProviderId::Gateway;
    }

    let only_grok_login = facts.available_sources.contains(CredentialSource::GrokSubscription)
        && !facts.available_sources.contains(CredentialSource::TrogonaiLogin)
        && !facts.available_sources.contains(CredentialSource::ChatgptSubscription);
    if only_grok_login {
        return ProviderId::Grok;
    }

    let only_codex_login = facts.available_sources.contains(CredentialSource::ChatgptSubscription)
        && !facts.available_sources.contains(CredentialSource::TrogonaiLogin)
        && !facts.available_sources.contains(CredentialSource::GrokSubscription);
    if only_codex_login {
        return ProviderId::Codex;
    }

    ProviderId::Gateway
}

/// Up to two providers to fall back to after logout removes one.
#[must_use]
pub fn logout_fallback_providers(facts: LogoutFacts) -> [Option<ProviderId>; 2] {
    let mut candidates = [None, None];
    let removed = decide_logout_provider(facts);
    if removed != facts.selected || removed == ProviderId::Gateway {
        return candidates;
    }

    let mut count = 0;
    for provider in [ProviderId::Gateway, ProviderId::Codex, ProviderId::Grok] {
        if provider == removed {
            continue;
        }
        let available = match provider {
            ProviderId::Gateway => {
                facts.available_sources.contains(CredentialSource::VercelOidcToken)
                    || facts.available_sources.contains(CredentialSource::AiGatewayApiKey)
                    || facts.available_sources.contains(CredentialSource::TrogonaiLogin)
                    || facts.available_sources.contains(CredentialSource::StoredKey)
            }
            ProviderId::Codex => facts.available_sources.contains(CredentialSource::ChatgptSubscription),
            ProviderId::Grok => facts.available_sources.contains(CredentialSource::GrokSubscription),
            ProviderId::Configured(_) => facts.available_sources.contains(CredentialSource::Configured),
        };
        if !available {
            continue;
        }
        candidates[count] = Some(provider);
        count += 1;
    }
    candidates
}

/// What sign-in completion should do after OAuth succeeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInCompletionAction {
    /// Gateway sign-in still needs the Vercel account step.
    Vercel,
    /// Switch routing to this provider.
    SwitchProvider(ProviderId),
    /// Activate this credential source without switching routing.
    ActivateSource(CredentialSource),
}

/// What sign-in completion should do once a provider is chosen.
#[must_use]
pub const fn sign_in_completion(provider: ProviderId, provider_routing_supported: bool) -> SignInCompletionAction {
    match provider {
        ProviderId::Gateway => SignInCompletionAction::Vercel,
        ProviderId::Codex => {
            if provider_routing_supported {
                SignInCompletionAction::SwitchProvider(ProviderId::Codex)
            } else {
                SignInCompletionAction::ActivateSource(CredentialSource::ChatgptSubscription)
            }
        }
        ProviderId::Grok => {
            if provider_routing_supported {
                SignInCompletionAction::SwitchProvider(ProviderId::Grok)
            } else {
                SignInCompletionAction::ActivateSource(CredentialSource::GrokSubscription)
            }
        }
        ProviderId::Configured(_) => SignInCompletionAction::ActivateSource(CredentialSource::Configured),
    }
}

/// Facts for deciding whether an auth failure may be replayed once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthReplayFacts {
    /// The gateway rejected the credential as unauthenticated.
    pub authentication_rejected: bool,
    /// The credential can still be refreshed.
    pub refreshable: bool,
    /// The delivery path is safe to retry on.
    pub delivery_safe: bool,
    /// A replay was already attempted for this failure.
    pub already_replayed: bool,
}

/// Whether an auth failure may be replayed once after refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthReplayDecision {
    /// Do not replay.
    Fail,
    /// Refresh and replay once.
    RefreshAndReplay,
}

/// Whether an auth failure may be replayed once after refresh.
#[must_use]
pub const fn decide_auth_replay(facts: AuthReplayFacts) -> AuthReplayDecision {
    if !facts.authentication_rejected || !facts.refreshable || !facts.delivery_safe || facts.already_replayed {
        return AuthReplayDecision::Fail;
    }
    AuthReplayDecision::RefreshAndReplay
}

#[cfg(test)]
mod tests;
