use super::{ProviderEntry, label, parse};
use trogonai_harness_types::config::CredentialSource;
use trogonai_harness_types::provider::ProviderId;

#[test]
fn a_route_answers_to_its_published_names_and_to_nothing_else() {
    assert_eq!(parse("vercel"), Some(ProviderId::Gateway));
    assert_eq!(parse("gateway"), Some(ProviderId::Gateway));
    assert_eq!(parse("AI-Gateway"), Some(ProviderId::Gateway));
    assert_eq!(parse("codex"), Some(ProviderId::Codex));
    assert_eq!(parse("grok"), Some(ProviderId::Grok));
    assert_eq!(parse("openai-codex"), None);
    assert_eq!(parse("chatgpt"), None);
    assert_eq!(parse(""), None);
}

#[test]
fn a_subscription_route_says_so_and_names_the_credential_it_produces() {
    assert!(ProviderEntry::of(ProviderId::Codex).expect("codex").subscription);
    assert!(ProviderEntry::of(ProviderId::Grok).expect("grok").subscription);
    assert!(!ProviderEntry::of(ProviderId::Gateway).expect("gateway").subscription);
    assert_eq!(
        ProviderEntry::of(ProviderId::Gateway).expect("gateway").login_source,
        CredentialSource::TrogonaiLogin
    );
    assert_eq!(label(&ProviderId::Grok), "Grok subscription");
}
