use std::collections::HashMap;

use super::*;
use sha2::{Digest, Sha256};

struct TestRegistry {
    bindings: HashMap<String, [u8; 32]>,
}

impl ConfiguredProviderRegistry for TestRegistry {
    fn binding_identity(&self, id: &str) -> Option<[u8; 32]> {
        self.bindings.get(id).copied()
    }
}

fn local_registry_binding() -> [u8; 32] {
    let mut hash = Sha256::new();
    hash_part(&mut hash, b"trogonai-configured-provider-v1");
    hash_part(&mut hash, b"local");
    hash_part(&mut hash, b"openai-chat-completions");
    hash_part(&mut hash, b"http://localhost:11434/v1");
    hash_part(&mut hash, b"none");
    hash.finalize().into()
}

fn hash_part(hasher: &mut Sha256, value: &[u8]) {
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value);
}

#[test]
fn provider_parsing_recognizes_builtins_and_validated_configured_names() {
    assert_eq!(ProviderId::parse("gateway"), Some(ProviderId::Gateway));
    assert_eq!(ProviderId::parse("CODEX"), Some(ProviderId::Codex));
    assert_eq!(ProviderId::parse("GROK"), Some(ProviderId::Grok));
    assert!(matches!(
        ProviderId::parse("openai-codex"),
        Some(ProviderId::Configured(_))
    ));
    assert_eq!(ProviderId::parse("bad/name"), None);
    assert_eq!(ProviderId::parse(""), None);
}

#[test]
fn an_explicit_provider_is_authorized_only_by_its_own_credential_origin() {
    assert!(ProviderId::Gateway.authorizes_credential(Some(CredentialSource::AiGatewayApiKey)));
    assert!(ProviderId::Gateway.authorizes_credential(Some(CredentialSource::TrogonaiLogin)));
    assert!(!ProviderId::Gateway.authorizes_credential(Some(CredentialSource::ChatgptSubscription)));
    assert!(ProviderId::Codex.authorizes_credential(Some(CredentialSource::ChatgptSubscription)));
    assert!(!ProviderId::Codex.authorizes_credential(Some(CredentialSource::AiGatewayApiKey)));
    assert!(!ProviderId::Codex.authorizes_credential(None));
    assert!(ProviderId::Grok.authorizes_credential(Some(CredentialSource::GrokSubscription)));
    assert!(!ProviderId::Grok.authorizes_credential(Some(CredentialSource::ChatgptSubscription)));
    assert!(!ProviderId::Gateway.authorizes_credential(Some(CredentialSource::GrokSubscription)));
}

#[test]
fn a_host_managed_credential_authorizes_every_provider() {
    assert!(ProviderId::Gateway.authorizes_credential(Some(CredentialSource::HostManaged)));
    assert!(ProviderId::Codex.authorizes_credential(Some(CredentialSource::HostManaged)));
    assert!(ProviderId::Grok.authorizes_credential(Some(CredentialSource::HostManaged)));
}

#[test]
fn no_provider_is_authorized_by_the_absence_of_a_credential_source() {
    assert!(!ProviderId::Gateway.authorizes_credential(None));
    assert!(!ProviderId::Codex.authorizes_credential(None));
    assert!(!ProviderId::Grok.authorizes_credential(None));
}

#[test]
fn a_provider_selection_round_trips_through_serde_json() {
    let selection = ProviderSelection {
        provider: ProviderId::Gateway,
        model: ModelId::new("anthropic/claude-opus-4").unwrap(),
    };
    let json = serde_json::to_string(&selection).unwrap();
    let restored: ProviderSelection = serde_json::from_str(&json).unwrap();
    assert_eq!(selection, restored);
}

#[test]
fn every_route_holds_its_own_value_and_answers_for_no_other() {
    let mut routes = ByProvider::new(1, 2, 3);

    assert_eq!(*routes.get(ProviderId::Gateway).expect("gateway slot"), 1);
    assert_eq!(*routes.get(ProviderId::Codex).expect("codex slot"), 2);
    assert_eq!(*routes.get(ProviderId::Grok).expect("grok slot"), 3);

    *routes.get_mut(ProviderId::Grok).expect("grok slot") = 30;
    assert_eq!(*routes.get(ProviderId::Grok).expect("grok slot"), 30);
    assert_eq!(*routes.get(ProviderId::Gateway).expect("gateway slot"), 1);
    assert_eq!(routes.map(|value| value * 2), ByProvider::new(2, 4, 60));
}

#[test]
fn a_gateway_only_set_leaves_the_subscription_routes_empty() {
    let routes = ByProvider::gateway_only("wired");

    assert_eq!(*routes.get(ProviderId::Gateway).expect("gateway slot"), Some("wired"));
    assert_eq!(*routes.get(ProviderId::Codex).expect("codex slot"), None);
    assert_eq!(*routes.get(ProviderId::Grok).expect("grok slot"), None);
    assert_eq!(routes.iter().filter(|(_, provider)| provider.is_some()).count(), 1);
}

#[test]
fn configured_provider_identity_serializes_its_binding_and_rejects_rebinding() {
    let registry = TestRegistry {
        bindings: HashMap::from([("local".to_owned(), local_registry_binding())]),
    };
    let unbound = ProviderId::parse("local").expect("local is valid");
    let bound = unbound.bind(&registry).expect("registry defines local");
    assert!(!unbound.same_authority(bound));

    let json = serde_json::to_string(&bound).expect("bound provider encodes");
    let decoded: ProviderId = serde_json::from_str(&json).expect("saved provider decodes");
    assert_eq!(decoded.label(), "local");
    assert!(decoded.same_authority(bound));

    let ProviderId::Configured(mut changed) = bound else {
        panic!("bound provider stays configured");
    };
    changed.binding.as_mut().expect("bound identity")[0] ^= 1;
    assert_eq!(
        ProviderId::Configured(changed).bind(&registry),
        Err(ProviderBindError::ConfiguredProviderChanged)
    );
    assert_eq!(
        bound.bind(&TestRegistry {
            bindings: HashMap::new(),
        }),
        Err(ProviderBindError::UnknownConfiguredProvider)
    );
    assert!(parse_saved(&serde_json::Value::String("local".into())).is_err());
    assert!(!ProviderId::Gateway.authorizes_credential(Some(CredentialSource::Configured)));
    assert!(!bound.authorizes_credential(Some(CredentialSource::AiGatewayApiKey)));
}

#[test]
fn provider_equality_compares_tags_before_names_and_name_keys_stay_name_only() {
    let gateway = ProviderId::parse("gateway").expect("gateway");
    let codex = ProviderId::parse("codex").expect("codex");
    assert!(gateway.eql(ProviderId::parse("gateway").expect("gateway")));
    assert!(!gateway.eql(codex));
    assert!(!gateway.eql(ProviderId::parse("local").expect("local")));

    let local = ProviderId::parse("local").expect("local");
    assert!(local.eql(ProviderId::parse("local").expect("local")));
    assert!(!local.eql(ProviderId::parse("remote").expect("remote")));

    let key = NameKey::from_provider(local);
    assert_eq!(key.label(), "local");
    assert!(key.eql_name("local"));
    assert!(!key.eql_name("remote"));
    assert!(key.eql_provider(local));
    assert!(!key.eql_provider(ProviderId::parse("remote").expect("remote")));

    let builtin_key = NameKey::from_provider(gateway);
    assert!(builtin_key.eql_name("gateway"));
    assert!(builtin_key.eql_provider(gateway));
}
