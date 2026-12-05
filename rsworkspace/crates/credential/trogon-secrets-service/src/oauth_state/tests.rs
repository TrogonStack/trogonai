use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use aws_lc_rs::hmac;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use buffa_types::google::protobuf::Timestamp;
use trogon_key_management::{KeyAdmission, KeyPurpose, KeyState, TenantId};
use trogonai_proto::connections::authorization_attempts::v1alpha1::{StateNonceId, StateSigningKeyVersion};
use trogonai_proto::connections::types::v1alpha1::AuthorizationAttemptId;
use zeroize::Zeroizing;

use super::*;

const NOW: i64 = 1_000;

fn tenant() -> TenantId {
    TenantId::new("tenant-a").expect("tenant")
}

fn purpose() -> KeyPurpose {
    KeyPurpose::new(OAUTH_STATE_KEY_PURPOSE).expect("purpose")
}

fn environment() -> OAuthStateEnvironment {
    OAuthStateEnvironment::new(tenant(), "prod", "console.example.com").expect("environment")
}

fn material(byte: u8) -> OAuthStateKeyMaterial {
    OAuthStateKeyMaterial::new(Zeroizing::new([byte; KEY_LEN]))
}

fn active(version: u32, byte: u8) -> OAuthStateKeyEntry {
    OAuthStateKeyEntry::active(version, tenant(), purpose(), NOW, material(byte)).expect("active key")
}

fn fixed_clock(now: i64) -> Arc<dyn Fn() -> i64 + Send + Sync> {
    Arc::new(move || now)
}

fn ring_with(entries: Vec<OAuthStateKeyEntry>, current_version: u32) -> OAuthStateKeyRing {
    OAuthStateKeyRing::new(environment(), current_version, entries, fixed_clock(NOW)).expect("ring")
}

fn ring() -> OAuthStateKeyRing {
    ring_with(vec![active(1, 7)], 1)
}

fn claims(version: u32, expires_at: i64) -> OAuthStateClaims {
    OAuthStateClaims {
        attempt_id: AuthorizationAttemptId {
            value: "attempt-123".to_owned(),
        },
        nonce_id: StateNonceId {
            value: "nonce-xyz".to_owned(),
        },
        audience: OAuthStateAudience {
            environment: "prod".to_owned(),
            callback_host: "console.example.com".to_owned(),
        },
        expires_at: Timestamp {
            seconds: expires_at,
            nanos: 0,
            ..Default::default()
        },
        signing_key_version: StateSigningKeyVersion { value: version },
    }
}

fn forge(ring: &OAuthStateKeyRing, version: u32, claims: &OAuthStateClaims) -> String {
    let payload = encode_payload(claims).expect("payload");
    let message = signed_message(&ring.environment().tenant, &payload);
    let entry = ring.keys.get(&version).expect("key");
    let tag = hmac::sign(&entry.material.hmac_key(), &message);
    let mut token = vec![OAUTH_STATE_TOKEN_VERSION];
    token.extend_from_slice(&payload);
    token.extend_from_slice(tag.as_ref());
    URL_SAFE_NO_PAD.encode(token)
}

#[test]
fn round_trips_exact_attempt_identity() {
    let ring = ring();
    let claims = claims(1, NOW + 300);

    let token = ring.sign(&claims).expect("sign");
    let verified = ring.verify(&token).expect("verify").expect("valid");

    assert_eq!(verified.attempt_id, claims.attempt_id);
    assert_eq!(verified.nonce_id, claims.nonce_id);
    assert_eq!(verified.audience, claims.audience);
    assert_eq!(verified.expires_at, claims.expires_at);
    assert_eq!(verified.signing_key_version, claims.signing_key_version);
}

#[test]
fn the_token_is_opaque_and_carries_no_readable_claims() {
    let ring = ring();
    let token = ring.sign(&claims(1, NOW + 300)).expect("sign");

    assert!(!token.contains("attempt-123"));
    assert!(!token.contains("nonce-xyz"));
    assert!(!token.contains("prod"));
    assert!(!token.contains("console.example.com"));
}

#[test]
fn signing_refuses_another_environment_or_callback_host() {
    let ring = ring();
    let mut wrong_environment = claims(1, NOW + 300);
    wrong_environment.audience.environment = "staging".to_owned();
    assert_eq!(
        ring.sign(&wrong_environment),
        Err(OAuthStateError::InvalidClaims("environment"))
    );

    let mut wrong_host = claims(1, NOW + 300);
    wrong_host.audience.callback_host = "evil.example.com".to_owned();
    assert_eq!(
        ring.sign(&wrong_host),
        Err(OAuthStateError::InvalidClaims("callback host"))
    );
}

#[test]
fn verification_refuses_state_minted_for_another_environment() {
    let other = OAuthStateKeyRing::new(
        OAuthStateEnvironment::new(tenant(), "staging", "console.example.com").expect("environment"),
        1,
        vec![active(1, 7)],
        fixed_clock(NOW),
    )
    .expect("ring");
    let mut other_claims = claims(1, NOW + 300);
    other_claims.audience.environment = "staging".to_owned();
    let token = other.sign(&other_claims).expect("sign");

    assert_eq!(ring().verify(&token).expect("verify"), None);
}

#[test]
fn signing_requires_the_authoritative_current_version() {
    let ring = ring();

    assert_eq!(
        ring.sign(&claims(2, NOW + 300)),
        Err(OAuthStateError::NotCurrentVersion)
    );
    assert_eq!(ring.current_version(), 1);
}

#[test]
fn rotation_makes_the_previous_version_verify_only() {
    let mut ring = ring();
    let old_token = ring.sign(&claims(1, NOW + 300)).expect("sign old");

    ring.rotate_at(active(2, 9), NOW + 100).expect("rotate");
    let new_token = ring.sign(&claims(2, NOW + 400)).expect("sign new");

    assert_eq!(ring.current_version(), 2);
    assert_eq!(
        ring.sign(&claims(1, NOW + 300)),
        Err(OAuthStateError::NotCurrentVersion)
    );
    let verified_old = ring.verify(&old_token).expect("verify old").expect("old valid");
    assert_eq!(verified_old.signing_key_version.value, 1);
    let verified_new = ring.verify(&new_token).expect("verify new").expect("new valid");
    assert_eq!(verified_new.signing_key_version.value, 2);
}

#[test]
fn a_retired_key_stops_at_the_historical_window() {
    let later = NOW + 100;
    let retired = OAuthStateKeyEntry::retired(1, tenant(), purpose(), NOW, NOW, material(7)).expect("retired");
    let ring = OAuthStateKeyRing::new(environment(), 2, vec![retired, active(2, 9)], fixed_clock(later)).expect("ring");

    let at_limit = claims(1, NOW + OAUTH_STATE_MAX_LIFETIME_SECONDS);
    let beyond_limit = claims(1, NOW + OAUTH_STATE_MAX_LIFETIME_SECONDS + 1);
    let at_limit_token = forge(&ring, 1, &at_limit);
    let beyond_limit_token = forge(&ring, 1, &beyond_limit);

    assert!(ring.verify(&at_limit_token).expect("verify").is_some());
    assert_eq!(ring.verify(&beyond_limit_token).expect("verify"), None);
}

#[test]
fn revocation_fails_immediately_and_rotation_restores_signing() {
    let mut ring = ring();
    let token = ring.sign(&claims(1, NOW + 300)).expect("sign");

    ring.revoke_at(1, NOW + 10).expect("revoke");

    assert_eq!(ring.verify(&token).expect("verify"), None);
    assert_eq!(ring.sign(&claims(1, NOW + 300)), Err(OAuthStateError::KeyIneligible));

    ring.rotate_at(active(2, 9), NOW + 20).expect("rotate");
    let new_token = ring.sign(&claims(2, NOW + 300)).expect("sign new");
    assert!(ring.verify(&new_token).expect("verify").is_some());
}

#[test]
fn a_retired_key_can_still_be_revoked() {
    let mut ring = ring();
    let token = ring.sign(&claims(1, NOW + 300)).expect("sign");
    ring.rotate_at(active(2, 9), NOW + 100).expect("rotate");
    assert!(ring.verify(&token).expect("verify").is_some());

    ring.revoke_at(1, NOW + 200).expect("revoke");

    assert_eq!(ring.verify(&token).expect("verify"), None);
}

#[test]
fn a_tampered_token_is_neutral() {
    let ring = ring();
    let token = ring.sign(&claims(1, NOW + 300)).expect("sign");
    let mut bytes = URL_SAFE_NO_PAD.decode(&token).expect("decode");
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    let tampered = URL_SAFE_NO_PAD.encode(bytes);

    assert_eq!(ring.verify(&tampered).expect("verify"), None);
}

#[test]
fn an_expired_token_is_neutral() {
    let now = Arc::new(AtomicI64::new(NOW));
    let clock = {
        let now = Arc::clone(&now);
        Arc::new(move || now.load(Ordering::SeqCst)) as Arc<dyn Fn() -> i64 + Send + Sync>
    };
    let ring = OAuthStateKeyRing::new(environment(), 1, vec![active(1, 7)], clock).expect("ring");
    let token = ring.sign(&claims(1, NOW + 10)).expect("sign");

    now.store(NOW + 10, Ordering::SeqCst);

    assert_eq!(ring.verify(&token).expect("verify"), None);
}

#[test]
fn a_far_future_expiry_is_refused_by_signing_and_verification() {
    let ring = ring();
    let too_long = claims(1, NOW + OAUTH_STATE_MAX_LIFETIME_SECONDS + 1);

    assert_eq!(ring.sign(&too_long), Err(OAuthStateError::InvalidClaims("expiry")));
    let forged = forge(&ring, 1, &too_long);
    assert_eq!(ring.verify(&forged).expect("verify"), None);
}

#[test]
fn malformed_tokens_are_neutral() {
    let ring = ring();
    let short = URL_SAFE_NO_PAD.encode([OAUTH_STATE_TOKEN_VERSION, 0, 1, 2]);
    let wrong_version = URL_SAFE_NO_PAD.encode([OAUTH_STATE_TOKEN_VERSION + 1; 80]);
    let mut truncated = URL_SAFE_NO_PAD
        .decode(ring.sign(&claims(1, NOW + 300)).expect("sign"))
        .expect("decode");
    truncated.truncate(20);

    for token in [
        String::new(),
        "not base64!".to_owned(),
        short,
        wrong_version,
        URL_SAFE_NO_PAD.encode(truncated),
    ] {
        assert_eq!(ring.verify(&token).expect("verify"), None, "token {token:?}");
    }
}

#[test]
fn a_key_from_another_tenant_or_purpose_is_refused() {
    let foreign_tenant = OAuthStateKeyEntry::active(
        1,
        TenantId::new("tenant-b").expect("tenant"),
        purpose(),
        NOW,
        material(7),
    )
    .expect("entry");
    assert_eq!(
        OAuthStateKeyRing::new(environment(), 1, vec![foreign_tenant], fixed_clock(NOW)).err(),
        Some(OAuthStateError::InvalidKeyRing("key scope"))
    );

    let foreign_purpose = OAuthStateKeyEntry::active(
        1,
        tenant(),
        KeyPurpose::new("sealing").expect("purpose"),
        NOW,
        material(7),
    )
    .expect("entry");
    assert_eq!(
        OAuthStateKeyRing::new(environment(), 1, vec![foreign_purpose], fixed_clock(NOW)).err(),
        Some(OAuthStateError::InvalidKeyRing("key scope"))
    );
}

#[test]
fn state_is_bound_to_its_tenant_even_when_the_environment_key_is_shared() {
    let tenant_b = TenantId::new("tenant-b").expect("tenant");
    let other_environment =
        OAuthStateEnvironment::new(tenant_b.clone(), "prod", "console.example.com").expect("environment");
    let other_key = OAuthStateKeyEntry::active(1, tenant_b, purpose(), NOW, material(7)).expect("key");
    let other_ring = OAuthStateKeyRing::new(other_environment, 1, vec![other_key], fixed_clock(NOW)).expect("ring");
    let signing_ring = ring();
    let token = signing_ring.sign(&claims(1, NOW + 300)).expect("sign");

    assert!(signing_ring.verify(&token).expect("verify in signing tenant").is_some());
    assert_eq!(other_ring.verify(&token).expect("verify in other tenant"), None);
}

#[test]
fn rotation_requires_a_new_active_version() {
    let mut ring = ring();

    assert_eq!(
        ring.rotate_at(active(1, 9), NOW + 10),
        Err(OAuthStateError::InvalidKeyRing("rotation version"))
    );
    assert_eq!(
        OAuthStateKeyEntry::active(0, tenant(), purpose(), NOW, material(9)).err(),
        Some(OAuthStateError::InvalidKeyRing("key version"))
    );
    let retired = OAuthStateKeyEntry::retired(2, tenant(), purpose(), NOW, NOW + 10, material(9)).expect("retired");
    assert_eq!(
        ring.rotate_at(retired, NOW + 10),
        Err(OAuthStateError::InvalidKeyRing("rotation key state"))
    );
}

#[test]
fn key_material_and_entries_redact_debug_output() {
    let entry = active(1, 7);

    let material_debug = format!("{:?}", material(7));
    let entry_debug = format!("{entry:?}");

    assert_eq!(material_debug, "OAuthStateKeyMaterial([REDACTED])");
    assert!(entry_debug.contains("[REDACTED]"));
    assert!(!entry_debug.contains("070707"));
}

#[test]
fn the_adapter_exposes_only_signing_verification_and_authority_operations() {
    let adapter = OAuthStateKeyRingAdapter::new(ring());
    let token = adapter.sign(claims(1, NOW + 300)).expect("sign");

    assert_eq!(adapter.current_version().expect("version"), 1);
    let verified = adapter.verify(&token).expect("verify").expect("valid");
    assert_eq!(verified.attempt_id.value, "attempt-123");

    adapter.rotate_at(active(2, 9), NOW + 10).expect("rotate");
    assert_eq!(adapter.current_version().expect("version"), 2);
    adapter.revoke_at(1, NOW + 20).expect("revoke");
    assert_eq!(adapter.verify(&token).expect("verify"), None);
}

#[test]
fn a_paused_or_non_active_key_cannot_sign_or_verify() {
    let paused = OAuthStateKeyEntry {
        admission: KeyAdmission::Paused,
        ..active(1, 7)
    };
    let paused_ring = OAuthStateKeyRing::new(environment(), 1, vec![paused], fixed_clock(NOW)).expect("ring");
    assert_eq!(
        paused_ring.sign(&claims(1, NOW + 300)),
        Err(OAuthStateError::KeyIneligible)
    );

    let mut ring = ring();
    let token = ring.sign(&claims(1, NOW + 300)).expect("sign");
    ring.keys.get_mut(&1).expect("key").admission = KeyAdmission::Paused;
    assert_eq!(ring.verify(&token).expect("verify"), None);
}

#[test]
fn a_key_cannot_be_used_before_activation() {
    let future = OAuthStateKeyEntry::active(1, tenant(), purpose(), NOW + 1, material(7)).expect("entry");
    let ring = OAuthStateKeyRing::new(environment(), 1, vec![future], fixed_clock(NOW)).expect("ring");

    assert_eq!(ring.sign(&claims(1, NOW + 300)), Err(OAuthStateError::KeyIneligible));
}

#[test]
fn key_state_tracks_rotation_and_revocation() {
    let mut ring = ring();
    assert_eq!(ring.keys.get(&1).expect("key").state(), KeyState::Active);

    ring.rotate_at(active(2, 9), NOW + 10).expect("rotate");
    assert_eq!(ring.keys.get(&1).expect("key").state(), KeyState::DecryptOnly);
    assert_eq!(ring.keys.get(&1).expect("key").retired_at(), Some(NOW + 10));

    ring.revoke_at(1, NOW + 20).expect("revoke");
    assert_eq!(ring.keys.get(&1).expect("key").state(), KeyState::Disabled);
    assert_eq!(ring.keys.get(&1).expect("key").revoked_at(), Some(NOW + 20));
}

#[cfg(feature = "connector-authority")]
mod connector_contract {
    use trogon_connector_control::authorization_attempts::CallbackStateVerifier;
    use trogon_connector_control::consent_redirect::{ConsentStateAudience, ConsentStateClaims, ConsentStateSigner};

    use super::*;

    #[test]
    fn the_adapter_is_the_connector_signer_and_verifier() {
        let adapter = OAuthStateKeyRingAdapter::new(ring());
        let verifier = adapter.clone();
        let claims = ConsentStateClaims {
            attempt_id: AuthorizationAttemptId {
                value: "attempt-connector".to_owned(),
            },
            nonce_id: StateNonceId {
                value: "nonce-connector".to_owned(),
            },
            audience: ConsentStateAudience {
                environment: "prod".to_owned(),
                callback_host: "console.example.com".to_owned(),
            },
            expires_at: Timestamp {
                seconds: NOW + 300,
                nanos: 0,
                ..Default::default()
            },
            signing_key_version: StateSigningKeyVersion { value: 1 },
        };

        let token = futures::executor::block_on(adapter.sign_state(claims.clone())).expect("sign");
        let verified = futures::executor::block_on(CallbackStateVerifier::verify(&verifier, &token))
            .expect("verify")
            .expect("valid");

        assert_eq!(verified.attempt_id, claims.attempt_id);
        assert_eq!(verified.state_nonce_id, claims.nonce_id);
        assert_eq!(verified.state_signing_version, claims.signing_key_version);

        adapter.revoke(1).expect("revoke");
        assert!(
            futures::executor::block_on(CallbackStateVerifier::verify(&verifier, &token))
                .expect("verify after revocation")
                .is_none()
        );
    }
}
