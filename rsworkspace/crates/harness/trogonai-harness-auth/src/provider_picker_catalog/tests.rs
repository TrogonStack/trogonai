use super::*;
use crate::provider_catalog::{ProviderEntry, parse};

#[test]
fn provider_options_expose_the_catalog_slugs_the_composer_accepts() {
    let mut buf = [""; MAX_PROVIDER_OPTIONS];
    let count = provider_options(&mut buf);

    assert!(count >= 2);
    assert_eq!(buf[0], "vercel");
    for slug in &buf[..count] {
        let id = parse(slug).expect("catalog slug parses");
        assert_eq!(
            *slug,
            ProviderEntry::of(id).map(|entry| entry.slug).unwrap_or(id.label())
        );
        assert!(!slug.contains(' '));
    }
}

#[test]
fn only_the_gateway_offers_a_method_column() {
    assert_eq!(provider_methods(ProviderId::Gateway).len(), 2);
    assert!(provider_methods(ProviderId::Codex).is_empty());
    assert!(provider_methods(ProviderId::Grok).is_empty());
}

#[test]
fn method_slugs_round_trip_and_stay_single_tokens() {
    for method in [Method::OAuth, Method::ApiKey] {
        let slug = method_slug(method);
        assert_eq!(parse_method(slug), Some(method));
        assert!(!slug.contains(' '));
    }
    assert_eq!(parse_method("nope"), None);
}

#[test]
fn method_ownership_of_credential_sources_is_disjoint() {
    assert!(method_matches_source(Method::OAuth, CredentialSource::TrogonaiLogin));
    assert!(method_matches_source(Method::ApiKey, CredentialSource::StoredKey));
    assert!(!method_matches_source(Method::OAuth, CredentialSource::StoredKey));
    assert!(!method_matches_source(Method::ApiKey, CredentialSource::TrogonaiLogin));
}

#[test]
fn key_field_shows_a_placeholder_when_empty_and_one_bullet_per_byte() {
    let mut buf = [0_u8; MAX_KEY_FIELD_BYTES];

    let empty = write_key_field(&mut buf, 0);
    assert!(empty.ends_with(KEY_FIELD_PLACEHOLDER));

    let typed = write_key_field(&mut buf, 3);
    assert_eq!(typed, "\u{2503} \u{2022}\u{2022}\u{2022}");

    let clamped = write_key_field(&mut buf, MAX_KEY_MASK_GLYPHS * 4);
    assert!(clamped.len() <= MAX_KEY_FIELD_BYTES);
}

#[test]
fn key_source_slugs_round_trip_and_map_to_their_credentials() {
    for source in [KeySource::Env, KeySource::Saved, KeySource::New] {
        assert_eq!(parse_key_source(key_source_slug(source)), Some(source));
    }
    assert_eq!(
        key_source_credential(KeySource::Env),
        Some(CredentialSource::AiGatewayApiKey)
    );
    assert_eq!(
        key_source_credential(KeySource::Saved),
        Some(CredentialSource::StoredKey)
    );
    assert_eq!(key_source_credential(KeySource::New), None);
}
