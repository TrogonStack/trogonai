#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use hmac::{Hmac, KeyInit as _, Mac as _};
use sha2::Sha256;
use trogon_connector_control::authorization_attempts::callback_gateway::{
    BROWSER_COOKIE_NAME, BindingKeyError, BrowserBindingKey, BrowserCookie, CallbackQuery, CallbackQueryError,
    CallbackStateAuthority as _, Ed25519StateSigner, HmacCallbackBindings, InitiatorBindingKeys, RotatingStateVerifier,
    SharedStateAuthority, SingleTenantStateAuthority, StateCodecError, StateKeyError, StateKeyring, StateSigningKey,
    TenantStateAuthorities,
};
use trogon_connector_control::authorization_attempts::{CallbackBindings as _, CallbackSession};
use trogon_connector_control::consent_redirect::{ConsentStateAudience, ConsentStateClaims, ConsentStateSigner as _};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::authorization_attempts::v1alpha1 as attempts_v1;

fn audience() -> ConsentStateAudience {
    ConsentStateAudience {
        environment: "production".to_owned(),
        callback_host: "console.example.invalid".to_owned(),
    }
}

fn claims(version: u32, expires_at: i64) -> ConsentStateClaims {
    ConsentStateClaims {
        attempt_id: types::AuthorizationAttemptId {
            value: "attempt-1".to_owned(),
        },
        nonce_id: attempts_v1::StateNonceId {
            value: "nonce-1".to_owned(),
        },
        audience: audience(),
        expires_at: buffa_types::google::protobuf::Timestamp {
            seconds: expires_at,
            nanos: 0,
            ..Default::default()
        },
        signing_key_version: attempts_v1::StateSigningKeyVersion { value: version },
    }
}

fn signer(version: u32, seed: u8) -> Ed25519StateSigner {
    Ed25519StateSigner::new(StateSigningKey::from_seed(version, [seed; 32]).expect("signing key"))
}

fn verifier(signer: &Ed25519StateSigner, now: i64) -> RotatingStateVerifier {
    let mut keyring = StateKeyring::new();
    keyring.insert(signer.verifying_key()).expect("keyring");
    RotatingStateVerifier::new(keyring, audience()).with_clock(move || now)
}

#[tokio::test]
async fn state_round_trips_through_the_consent_signer() {
    let signer = signer(1, 7);
    let verifier = verifier(&signer, 1_000);
    let state = signer.sign_state(claims(1, 1_600)).await.expect("sign");

    let verified = verifier.verify_token(&state).expect("verified");

    assert_eq!(verified.attempt_id.value, "attempt-1");
    assert_eq!(verified.state_nonce_id.value, "nonce-1");
    assert_eq!(verified.state_signing_version.value, 1);
}

#[tokio::test]
async fn a_previous_key_verifies_after_rotation_until_it_is_revoked() {
    let old = signer(1, 1);
    let new = signer(2, 2);
    let state = old.sign_state(claims(1, 1_600)).await.expect("sign");
    let mut keyring = StateKeyring::new();
    keyring.insert(old.verifying_key()).expect("old");
    keyring.insert(new.verifying_key()).expect("new");
    let verifier = RotatingStateVerifier::new(keyring.clone(), audience()).with_clock(|| 1_000);

    assert!(verifier.verify_token(&state).is_some());

    keyring.revoke(1);
    let verifier = RotatingStateVerifier::new(keyring, audience()).with_clock(|| 1_000);
    assert!(verifier.verify_token(&state).is_none());
}

#[tokio::test]
async fn state_rejects_unknown_keys_wrong_audiences_expiry_and_tampering() {
    let state_signer = signer(1, 3);
    let state = state_signer.sign_state(claims(1, 1_600)).await.expect("sign");

    let mut empty = StateKeyring::new();
    empty.insert(state_signer.verifying_key()).expect("key");
    let wrong_audience = RotatingStateVerifier::new(
        empty.clone(),
        ConsentStateAudience {
            environment: "staging".to_owned(),
            callback_host: "console.example.invalid".to_owned(),
        },
    )
    .with_clock(|| 1_000);
    assert!(wrong_audience.verify_token(&state).is_none());

    let expired = RotatingStateVerifier::new(empty.clone(), audience()).with_clock(|| 1_600);
    assert!(expired.verify_token(&state).is_none());

    let mut tampered = state.clone();
    tampered.replace_range(10..11, if &tampered[10..11] == "A" { "B" } else { "A" });
    let verifier_with_key = RotatingStateVerifier::new(empty, audience()).with_clock(|| 1_000);
    assert!(verifier_with_key.verify_token(&tampered).is_none());

    let unknown = verifier(&signer(2, 4), 1_000);
    assert!(unknown.verify_token(&state).is_none());
}

#[tokio::test]
async fn signer_and_keyring_refuse_version_confusion() {
    let signer = signer(1, 5);
    let error = signer.sign_state(claims(2, 1_600)).await.expect_err("version");
    assert_eq!(error, StateCodecError::VersionMismatch);

    let mut keyring = StateKeyring::new();
    keyring.insert(signer.verifying_key()).expect("first");
    let conflict = StateSigningKey::from_seed(1, [9; 32]).expect("key").verifying_key();
    assert_eq!(keyring.insert(conflict), Err(StateKeyError::Conflict));
    assert_eq!(
        StateSigningKey::from_seed(0, [1; 32]).err(),
        Some(StateKeyError::Version)
    );
}

fn session() -> CallbackSession {
    CallbackSession {
        tenant_account_id: "tenant".to_owned(),
        principal_id: "person".to_owned(),
    }
}

fn attempt_id() -> types::AuthorizationAttemptId {
    types::AuthorizationAttemptId {
        value: "attempt-1".to_owned(),
    }
}

#[test]
fn browser_digest_is_hmac_of_the_cookie_value() {
    let key = BrowserBindingKey::from_bytes([4; 32]);
    let mut expected = Hmac::<Sha256>::new_from_slice(&[4; 32]).expect("hmac");
    expected.update(b"cookie-value");

    let digest = key.digest("cookie-value");

    assert_eq!(digest.value, expected.finalize().into_bytes().to_vec());
}

#[test]
fn initiator_binding_uses_the_adr_length_prefixed_layout() {
    let keys = InitiatorBindingKeys::new(1, [6; 32]).expect("keys");
    let binding = keys.binding(1, &session(), &attempt_id()).expect("binding");
    assert_eq!(binding.key_version, 1);
    assert_eq!(binding.digest.len(), 32);

    let mut mac = Hmac::<Sha256>::new_from_slice(&[6; 32]).expect("hmac");
    for component in [
        b"connection-oauth-initiator-v1".as_slice(),
        b"tenant".as_slice(),
        b"attempt-1".as_slice(),
        b"person".as_slice(),
    ] {
        mac.update(&(component.len() as u32).to_be_bytes());
        mac.update(component);
    }
    assert_eq!(binding.digest, mac.finalize().into_bytes().to_vec());
}

#[test]
fn initiator_binding_honors_pinned_rotation_and_revocation() {
    let keys = InitiatorBindingKeys::new(2, [2; 32])
        .expect("keys")
        .with_previous(1, [1; 32])
        .expect("previous");
    assert!(keys.binding(1, &session(), &attempt_id()).is_some());
    assert!(keys.binding(3, &session(), &attempt_id()).is_none());

    let revoked = keys.revoke(1);
    assert!(revoked.binding(1, &session(), &attempt_id()).is_none());
    assert!(revoked.binding(2, &session(), &attempt_id()).is_some());
}

#[test]
fn browser_cookie_is_host_prefixed_and_round_trips_once() {
    let cookie = BrowserCookie::generate().expect("cookie");
    let header = format!("other=value; {}", cookie.set_cookie(600));
    let parsed = BrowserCookie::from_cookie_header(&header).expect("cookie");
    assert_eq!(parsed.value(), cookie.value());

    let set_cookie = cookie.set_cookie(600);
    assert!(set_cookie.starts_with(&format!("{BROWSER_COOKIE_NAME}=")));
    assert!(set_cookie.contains("Secure"));
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Lax"));
    assert!(set_cookie.contains("Path=/"));
    assert!(!set_cookie.contains("Domain="));

    let duplicate = format!(
        "{}={}; {}={}",
        BROWSER_COOKIE_NAME,
        cookie.value(),
        BROWSER_COOKIE_NAME,
        cookie.value()
    );
    assert!(BrowserCookie::from_cookie_header(&duplicate).is_none());
    assert!(BrowserCookie::from_cookie_header("other=1").is_none());
    assert!(BrowserCookie::parse_value("not-a-cookie").is_none());
}

#[test]
fn callback_query_accepts_only_the_named_parameters() {
    let query = CallbackQuery::parse("state=abc&code=xyz&iss=https%3A%2F%2Fissuer.example.invalid").expect("query");
    assert_eq!(query.state, "abc");
    assert_eq!(query.code.as_deref(), Some("xyz"));
    assert_eq!(query.response_issuer.as_deref(), Some("https://issuer.example.invalid"));

    assert_eq!(
        CallbackQuery::parse("state=abc&code=xyz&error=access_denied"),
        Err(CallbackQueryError::Response)
    );
    assert_eq!(
        CallbackQuery::parse("state=abc&state=def"),
        Err(CallbackQueryError::DuplicateParameter)
    );
    assert_eq!(
        CallbackQuery::parse("state=abc&tenant=other"),
        Err(CallbackQueryError::UnknownParameter)
    );
    assert_eq!(CallbackQuery::parse("code=xyz"), Err(CallbackQueryError::State));
}

#[tokio::test]
async fn hmac_bindings_return_none_for_an_empty_cookie_or_unknown_key() {
    let bindings = HmacCallbackBindings::new(
        BrowserBindingKey::from_bytes([1; 32]),
        InitiatorBindingKeys::new(1, [2; 32]).expect("keys"),
    );
    assert!(bindings.browser_digest("").await.expect("browser").is_none());
    assert!(
        bindings
            .initiator_binding(9, &session(), &attempt_id())
            .await
            .expect("initiator")
            .is_none()
    );
}

#[tokio::test]
async fn state_authority_is_selected_by_the_verified_tenant() {
    let tenant_a = signer(1, 21);
    let tenant_b = signer(1, 22);
    let state = tenant_a.sign_state(claims(1, 1_600)).await.expect("sign");
    let single = SingleTenantStateAuthority::new("tenant-a", verifier(&tenant_a, 1_000));
    assert!(single.verify_for("tenant-a", &state).await.expect("verify").is_some());
    assert!(single.verify_for("tenant-b", &state).await.expect("verify").is_none());

    let mut authorities = TenantStateAuthorities::new();
    authorities
        .insert("tenant-a", verifier(&tenant_a, 1_000))
        .expect("tenant a");
    authorities
        .insert("tenant-b", verifier(&tenant_b, 1_000))
        .expect("tenant b");
    assert!(
        authorities
            .verify_for("tenant-a", &state)
            .await
            .expect("verify")
            .is_some()
    );
    assert!(
        authorities
            .verify_for("tenant-b", &state)
            .await
            .expect("verify")
            .is_none()
    );
    assert!(
        authorities
            .verify_for("tenant-c", &state)
            .await
            .expect("verify")
            .is_none()
    );
}

#[test]
fn binding_key_versions_must_be_positive() {
    assert_eq!(
        InitiatorBindingKeys::new(0, [0; 32]).err(),
        Some(BindingKeyError::Version)
    );
}

#[test]
fn shared_state_authority_clones_one_handle() {
    #[derive(Clone)]
    struct SharedFlag(Arc<AtomicBool>);

    let authority = SharedStateAuthority::new(SharedFlag(Arc::new(AtomicBool::new(false))));
    let signer = authority.signer();
    let verifier = authority.verifier();
    signer.0.store(true, Ordering::SeqCst);
    assert!(verifier.0.load(Ordering::SeqCst));
}

#[test]
fn callback_client_id_requires_a_single_bounded_code_response_and_stays_out_of_debug() {
    let parsed = CallbackQuery::parse("state=abc&code=xyz&client_id=registered.a-b_c~d").expect("callback");
    assert_eq!(parsed.response_client_id.as_deref(), Some("registered.a-b_c~d"));
    assert!(!format!("{parsed:?}").contains("registered"));
    for query in [
        "state=abc&client_id=client",
        "state=abc&code=&client_id=client",
        "state=abc&error=denied&client_id=client",
        "state=abc&code=xyz&client_id=%FF",
        "state=abc&code=xyz&client_id=a%20b",
    ] {
        assert_eq!(CallbackQuery::parse(query), Err(CallbackQueryError::Response));
    }
    assert_eq!(
        CallbackQuery::parse(&format!("state=abc&code=xyz&client_id={}", "c".repeat(257))),
        Err(CallbackQueryError::Response)
    );
    assert_eq!(
        CallbackQuery::parse("state=abc&code=xyz&client_id=a&client%5Fid=b"),
        Err(CallbackQueryError::DuplicateParameter)
    );
}
