use trogonai_harness_types::ProviderId;

use super::{ConfiguredCredentialSlot, ConfiguredProviderCredentials, credential_remedy, missing_credential_help};
use crate::credential_types::{MISSING_CHATGPT_CREDENTIAL_MESSAGE, MISSING_CREDENTIAL_MESSAGE};

struct Slots(Vec<(&'static str, ConfiguredCredentialSlot)>);

impl ConfiguredProviderCredentials for Slots {
    fn credential_slot(&self, label: &str) -> Option<ConfiguredCredentialSlot> {
        self.0
            .iter()
            .find(|(name, _)| *name == label)
            .map(|(_, slot)| slot.clone())
    }
}

fn openrouter_reading_its_variable() -> Slots {
    Slots(vec![(
        "openrouter",
        ConfiguredCredentialSlot::Bearer {
            env_var: "OPENROUTER_API_KEY".to_owned(),
        },
    )])
}

fn configured(label: &str) -> ProviderId {
    ProviderId::parse(label).expect("a configured identity")
}

#[test]
fn a_configured_provider_without_its_key_is_named_with_the_variable_it_reads() {
    let help = missing_credential_help(configured("openrouter"), &openrouter_reading_its_variable());

    assert_eq!(
        help,
        "Provider openrouter has no key. Set OPENROUTER_API_KEY, or save a key with trogonai-agent setup openrouter."
    );
}

#[test]
fn a_configured_provider_reading_an_api_key_header_is_told_the_same_variable() {
    let slots = Slots(vec![(
        "local",
        ConfiguredCredentialSlot::ApiKeyHeader {
            env_var: "LOCAL_KEY".to_owned(),
        },
    )]);

    assert_eq!(
        missing_credential_help(configured("local"), &slots),
        "Provider local has no key. Set LOCAL_KEY, or save a key with trogonai-agent setup local."
    );
}

#[test]
fn a_configured_provider_the_settings_do_not_describe_is_sent_to_the_providers_section() {
    let help = missing_credential_help(configured("missing"), &openrouter_reading_its_variable());

    assert_eq!(
        help,
        "A configured provider is selected but unavailable. Check the providers section of your settings; no other credential was selected."
    );
}

#[test]
fn the_gateway_route_keeps_the_gateway_sign_in_message() {
    let help = missing_credential_help(ProviderId::Gateway, &openrouter_reading_its_variable());

    assert_eq!(help, MISSING_CREDENTIAL_MESSAGE);
}

#[test]
fn a_subscription_route_keeps_its_own_login_message() {
    let help = missing_credential_help(ProviderId::Codex, &openrouter_reading_its_variable());

    assert_eq!(help, MISSING_CHATGPT_CREDENTIAL_MESSAGE);
}

#[test]
fn a_configured_provider_that_sends_no_credential_has_no_remedy() {
    let slots = Slots(vec![("open", ConfiguredCredentialSlot::None)]);

    assert_eq!(credential_remedy(configured("open"), &slots), None);
}
