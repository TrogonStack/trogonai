use super::*;

#[test]
fn premium_latency_requires_provider_model_catalog_and_routing_support() {
    let routing = ProviderRouting::gateway_default();
    let preference = ServiceTierPreference::Ultrafast;
    for (provider, model, capability, expected) in [
        (
            ProviderId::Codex,
            "openai/gpt-6-astra",
            PremiumLatencyCapability::Ultrafast,
            Err(PremiumLatencyError::Provider),
        ),
        (
            ProviderId::Gateway,
            "anthropic/model",
            PremiumLatencyCapability::Ultrafast,
            Err(PremiumLatencyError::Model),
        ),
        (
            ProviderId::Gateway,
            "openai/gpt-5.6-sol",
            PremiumLatencyCapability::Ultrafast,
            Err(PremiumLatencyError::Model),
        ),
        (
            ProviderId::Gateway,
            "openai/gpt-6-astra",
            PremiumLatencyCapability::Unknown,
            Err(PremiumLatencyError::Catalog),
        ),
        (
            ProviderId::Gateway,
            "openai/gpt-6-astra",
            PremiumLatencyCapability::Unsupported,
            Err(PremiumLatencyError::Catalog),
        ),
        (
            ProviderId::Gateway,
            "openai/gpt-6.1-sol",
            PremiumLatencyCapability::Ultrafast,
            Ok(()),
        ),
    ] {
        assert_eq!(admit(preference, provider, model, capability, &routing), expected);
    }
    assert_eq!(
        admit(
            ServiceTierPreference::Off,
            ProviderId::Codex,
            "anything",
            PremiumLatencyCapability::Unknown,
            &routing
        ),
        Ok(())
    );
}
