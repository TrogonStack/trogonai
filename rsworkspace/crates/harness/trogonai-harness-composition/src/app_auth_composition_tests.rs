use super::*;

struct Slots(
    Vec<(
        &'static str,
        trogonai_harness_auth::configured_credentials::ConfiguredCredentialSlot,
    )>,
);

impl ConfiguredProviderCredentials for Slots {
    fn credential_slot(
        &self,
        label: &str,
    ) -> Option<trogonai_harness_auth::configured_credentials::ConfiguredCredentialSlot> {
        self.0
            .iter()
            .find(|(name, _)| *name == label)
            .map(|(_, slot)| slot.clone())
    }
}

fn openrouter_reading_its_variable() -> Slots {
    Slots(vec![(
        "openrouter",
        trogonai_harness_auth::configured_credentials::ConfiguredCredentialSlot::Bearer {
            env_var: "OPENROUTER_API_KEY".to_owned(),
        },
    )])
}

fn openrouter() -> ProviderId {
    ProviderId::parse("openrouter").expect("a configured provider id")
}

#[test]
fn a_prompt_for_a_configured_provider_without_its_key_is_refused_naming_the_key() {
    let refusal = missing_prompt_credential_refusal(openrouter(), false, &openrouter_reading_its_variable())
        .expect("a prompt with no key for its configured provider is refused");

    assert_eq!(refusal.tone, NoticeTone::Warning);
    assert_eq!(
        refusal.body,
        "Provider openrouter has no key. Set OPENROUTER_API_KEY, or save a key with trogonai-agent setup openrouter."
    );
}

#[test]
fn a_prompt_with_its_key_in_hand_is_not_refused() {
    assert!(missing_prompt_credential_refusal(openrouter(), true, &openrouter_reading_its_variable()).is_none());
}

#[test]
fn a_configured_provider_that_sends_no_key_is_not_refused() {
    let slots = Slots(vec![(
        "openrouter",
        trogonai_harness_auth::configured_credentials::ConfiguredCredentialSlot::None,
    )]);

    assert!(missing_prompt_credential_refusal(openrouter(), false, &slots).is_none());
}

#[test]
fn gateway_and_subscription_routes_keep_their_own_sign_in_flow() {
    for provider in [ProviderId::Gateway, ProviderId::Codex, ProviderId::Grok] {
        assert!(missing_prompt_credential_refusal(provider, false, &openrouter_reading_its_variable()).is_none());
    }
}

#[test]
fn the_interactive_missing_key_text_for_a_configured_provider_names_its_key() {
    assert_eq!(
        missing_prompt_credential_message(openrouter(), &openrouter_reading_its_variable()),
        "Provider openrouter has no key. Set OPENROUTER_API_KEY, or save a key with trogonai-agent setup openrouter."
    );
    assert_eq!(
        missing_prompt_credential_message(ProviderId::Gateway, &openrouter_reading_its_variable()),
        MISSING_INTERACTIVE_CREDENTIAL_MESSAGE
    );
}

/// A configured provider never gets the gateway's sign-in text, even when
/// settings no longer say which key it reads.
#[test]
fn the_interactive_missing_key_text_for_an_unlisted_provider_points_at_its_settings() {
    assert_eq!(
        missing_prompt_credential_message(openrouter(), &Slots(Vec::new())),
        "A configured provider is selected but unavailable. Check the providers section of your settings; no other \
         credential was selected."
    );
}
