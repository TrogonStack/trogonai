use super::*;

#[test]
fn provider_switch_and_logout_decisions_are_pure_and_provider_keyed() {
    assert_eq!(
        decide_provider_switch(ProviderSwitchFacts {
            current: ProviderId::Codex,
            target: ProviderId::Codex,
            target_credential_ready: true,
            intent: ProviderSwitchIntent::Manual,
            stream_active: false,
            queued_prompts: 0,
        }),
        ProviderSwitchDecision::NoChange
    );
    assert_eq!(
        decide_provider_switch(ProviderSwitchFacts {
            current: ProviderId::Gateway,
            target: ProviderId::Grok,
            target_credential_ready: true,
            intent: ProviderSwitchIntent::Manual,
            stream_active: true,
            queued_prompts: 0,
        }),
        ProviderSwitchDecision::Busy
    );

    let inventory = SourceSet::empty().with(CredentialSource::ChatgptSubscription);
    assert_eq!(
        decide_logout_provider(LogoutFacts {
            requested: None,
            selected: ProviderId::Gateway,
            active_source: None,
            available_sources: inventory,
        }),
        ProviderId::Codex
    );
    assert_eq!(
        decide_logout_provider(LogoutFacts {
            requested: Some(ProviderId::Grok),
            selected: ProviderId::Codex,
            active_source: Some(CredentialSource::ChatgptSubscription),
            available_sources: inventory,
        }),
        ProviderId::Grok
    );
}

#[test]
fn logout_fallback_prefers_gateway_then_the_remaining_subscription() {
    let sources = SourceSet::empty()
        .with(CredentialSource::AiGatewayApiKey)
        .with(CredentialSource::ChatgptSubscription)
        .with(CredentialSource::GrokSubscription);
    for provider in [ProviderId::Codex, ProviderId::Grok] {
        let candidates = logout_fallback_providers(LogoutFacts {
            requested: Some(provider),
            selected: provider,
            active_source: None,
            available_sources: sources,
        });
        assert_eq!(candidates[0], Some(ProviderId::Gateway));
        assert_eq!(
            candidates[1],
            Some(if provider == ProviderId::Codex {
                ProviderId::Grok
            } else {
                ProviderId::Codex
            })
        );
    }
}

#[test]
fn default_logout_honors_an_active_trogonai_login_before_other_subscriptions() {
    for other in [ProviderId::Codex, ProviderId::Grok] {
        let subscription = if other == ProviderId::Codex {
            CredentialSource::ChatgptSubscription
        } else {
            CredentialSource::GrokSubscription
        };
        let mut facts = LogoutFacts {
            requested: None,
            selected: ProviderId::Gateway,
            active_source: Some(CredentialSource::TrogonaiLogin),
            available_sources: SourceSet::empty().with(subscription),
        };
        assert_eq!(decide_logout_provider(facts), ProviderId::Gateway);

        facts.requested = Some(other);
        assert_eq!(decide_logout_provider(facts), other);

        facts.requested = None;
        facts.selected = other;
        assert_eq!(decide_logout_provider(facts), other);

        facts.selected = ProviderId::Gateway;
        facts.active_source = Some(CredentialSource::AiGatewayApiKey);
        assert_eq!(decide_logout_provider(facts), other);
    }
}

#[test]
fn logout_fallback_excludes_inactive_removal_and_disconnected_providers() {
    let mut facts = LogoutFacts {
        requested: Some(ProviderId::Codex),
        selected: ProviderId::Grok,
        active_source: Some(CredentialSource::GrokSubscription),
        available_sources: SourceSet::empty()
            .with(CredentialSource::AiGatewayApiKey)
            .with(CredentialSource::GrokSubscription),
    };
    assert_eq!(logout_fallback_providers(facts), [None, None]);

    facts.selected = ProviderId::Codex;
    facts.available_sources = SourceSet::empty().with(CredentialSource::GrokSubscription);
    assert_eq!(logout_fallback_providers(facts), [Some(ProviderId::Grok), None]);

    facts.available_sources = SourceSet::empty();
    assert_eq!(logout_fallback_providers(facts), [None, None]);
}

#[test]
fn sign_in_completion_selects_routing_or_credential_activation_without_effects() {
    assert_eq!(
        sign_in_completion(ProviderId::Codex, true),
        SignInCompletionAction::SwitchProvider(ProviderId::Codex)
    );
    assert_eq!(
        sign_in_completion(ProviderId::Grok, false),
        SignInCompletionAction::ActivateSource(CredentialSource::GrokSubscription)
    );
    assert_eq!(
        sign_in_completion(ProviderId::Gateway, true),
        SignInCompletionAction::Vercel
    );
}

#[test]
fn auth_replay_is_one_delivery_safe_refresh_outside_semantic_policy() {
    let eligible = AuthReplayFacts {
        authentication_rejected: true,
        refreshable: true,
        delivery_safe: true,
        already_replayed: false,
    };
    assert_eq!(decide_auth_replay(eligible), AuthReplayDecision::RefreshAndReplay);

    assert_eq!(
        decide_auth_replay(AuthReplayFacts {
            already_replayed: true,
            ..eligible
        }),
        AuthReplayDecision::Fail
    );
    assert_eq!(
        decide_auth_replay(AuthReplayFacts {
            delivery_safe: false,
            ..eligible
        }),
        AuthReplayDecision::Fail
    );
}
