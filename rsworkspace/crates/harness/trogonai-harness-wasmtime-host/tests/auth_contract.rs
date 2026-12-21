//! Authentication and credential exposure contract regression tests.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use trogonai_harness_wasmtime_host::{Capability, ComponentProfile, declared_capabilities};

const LEASE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../wit/deps/trogonstack-trogonai-provider-0.1.0/credential-lease.wit"
));
const PROVIDER_WORLDS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../wit/deps/trogonstack-trogonai-provider-0.1.0/worlds.wit"
));
const AUTHENTICATION: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../wit/authentication.wit"));
const ACTIVE_WORLDS: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../wit/worlds.wit"));
const EMBED: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../wit/embed.wit"));

#[test]
fn provider_leases_bind_authority_without_returning_secrets() {
    assert!(LEASE.contains("resource lease"));
    assert!(LEASE.contains("route-id: string"));
    assert!(LEASE.contains("account-id: option<string>"));
    assert!(LEASE.contains("expires-at-millis: option<u64>"));
    assert!(LEASE.contains("generation: u64"));
    assert!(LEASE.contains("authorize: async func(request: borrow<request>)"));
    assert!(!LEASE.contains("token:"));
    assert!(!LEASE.contains("secret:"));
    assert!(!LEASE.contains("credential: list<u8>"));
}

#[test]
fn lease_failures_preserve_revocation_and_destination_policy() {
    for outcome in [
        "expired",
        "revoked",
        "destination-denied",
        "redirect-denied",
        "conflict",
    ] {
        assert!(LEASE.contains(outcome), "missing lease outcome: {outcome}");
    }
}

#[test]
fn lease_only_provider_world_cannot_read_the_oauth_store() {
    let http_provider = PROVIDER_WORLDS
        .split("world http-provider")
        .nth(1)
        .expect("HTTP provider world")
        .split('}')
        .next()
        .expect("HTTP provider body");
    assert!(http_provider.contains("import credential-lease"));
    assert!(!http_provider.contains("oauth-store"));
}

#[test]
fn product_auth_covers_lifecycle_without_token_values() {
    for operation in ["inspect:", "begin:", "select-account:", "logout:"] {
        assert!(
            AUTHENTICATION.contains(operation),
            "missing auth operation: {operation}"
        );
    }
    assert!(AUTHENTICATION.contains("stream<result<sign-in-event, auth-error>>"));
    assert!(AUTHENTICATION.contains("cancel: func()"));
    assert!(!AUTHENTICATION.contains("access-token"));
    assert!(!AUTHENTICATION.contains("refresh-token"));
    assert!(!AUTHENTICATION.contains("list<u8>"));
}

#[test]
fn product_auth_stays_unactivated_until_a_native_adapter_exists() {
    assert!(!ACTIVE_WORLDS.contains("import authentication"));
}

#[test]
fn active_worlds_do_not_import_the_oauth_store() {
    for (source, world) in [(ACTIVE_WORLDS, "core"), (ACTIVE_WORLDS, "terminal"), (EMBED, "embed")] {
        let body = source
            .split(&format!("world {world}"))
            .nth(1)
            .unwrap_or_else(|| panic!("missing world {world}"))
            .split('}')
            .next()
            .unwrap_or_else(|| panic!("missing body for {world}"));
        assert!(!body.contains("oauth-store"), "{world} must not import oauth-store");
    }
}

#[test]
fn embed_configuration_refuses_a_credential_field() {
    assert!(EMBED.contains("A credential field is refused"));
    assert!(!EMBED.contains("credential:"));
}

#[test]
fn active_profiles_do_not_declare_raw_oauth_access() {
    for profile in [
        ComponentProfile::Core,
        ComponentProfile::Terminal,
        ComponentProfile::Embed,
    ] {
        assert!(
            !declared_capabilities(profile).contains(&Capability::OauthStore),
            "{profile:?} must not declare oauth-store"
        );
    }
}
