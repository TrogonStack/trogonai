use std::time::Duration;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::Url;
use testcontainers_modules::testcontainers::{
    GenericImage, ImageExt,
    core::{IntoContainerPort, WaitFor},
};
use trogon_key_management::{
    BindingVersion, KeyAdmission, KeyBackendLifecycle, KeyBinding, KeyCapability, KeyPurpose, KeyState,
    KeyUseDenialReason, ResourceId, ResourceTypeId, TenantId, test_support::check_signing_conformance,
};
use trogon_nats::test_support::{published_port, start_tied};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_json, method, path},
};
use zeroize::Zeroizing;

use super::*;
use crate::tests::{TestView, key_binding_with};

fn signing_binding(tenant: &str) -> Result<AuthenticatedBinding, Box<dyn std::error::Error>> {
    Ok(AuthenticatedBinding::new(
        TenantId::new(tenant)?,
        ResourceTypeId::new("workload-grant-issuer")?,
        ResourceId::new("issuer-a")?,
        KeyPurpose::new("grant-signing")?,
        BindingVersion::new(1)?,
    ))
}

fn signing_key(key: &KeyRef, binding: &AuthenticatedBinding, capability: KeyCapability) -> KeyBinding {
    key_binding_with(
        key,
        binding,
        KeyState::Active,
        KeyAdmission::Enabled,
        KeyBackendLifecycle::Active,
        capability,
    )
}

/// Not a real SPKI encoding; parsing only needs a PEM frame around base64.
const PEM: &str = "-----BEGIN PUBLIC KEY-----\nAAEC\n-----END PUBLIC KEY-----\n";

type SigningFixture = (OpenBaoTransit<reqwest::Client, TestView>, KeyRef, AuthenticatedBinding);

fn backend(server: &MockServer, capability: KeyCapability) -> Result<SigningFixture, Box<dyn std::error::Error>> {
    let key = KeyRef::new("grant-key")?;
    let binding = signing_binding("tenant")?;
    let view = TestView::default();
    view.set(signing_key(&key, &binding, capability))?;
    let mut transit = OpenBaoTransit::new(
        Url::parse(&server.uri())?,
        Zeroizing::new("token".to_owned()),
        Duration::from_secs(5),
        view,
    )?;
    transit.bind_key(key.clone(), "grants".into(), "issuer".into())?;
    Ok((transit, key, binding))
}

fn input() -> Result<SigningInput, Box<dyn std::error::Error>> {
    Ok(SigningInput::new(b"header.payload".to_vec())?)
}

#[tokio::test]
async fn sign_names_the_version_and_asks_for_the_jws_encoding() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let raw = [7u8; 64];
    Mock::given(method("POST"))
        .and(path("/v1/grants/sign/issuer"))
        .and(body_json(serde_json::json!({
            "input": STANDARD.encode(b"header.payload"),
            "key_version": 2,
            "hash_algorithm": "sha2-256",
            "marshaling_algorithm": "jws",
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": {"signature": format!("vault:v2:{}", URL_SAFE_NO_PAD.encode(raw))}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let (transit, key, binding) = backend(&server, KeyCapability::JwsSigning)?;
    let signature = transit.sign_jws(&key, KeyVersion::new(2)?, &input()?, &binding).await?;
    assert_eq!(signature.version(), KeyVersion::new(2)?);
    assert_eq!(signature.as_bytes(), raw);
    Ok(())
}

#[tokio::test]
async fn a_signature_from_another_version_or_of_the_wrong_length_is_refused() -> Result<(), Box<dyn std::error::Error>>
{
    for signature in [
        format!("vault:v1:{}", URL_SAFE_NO_PAD.encode([7u8; 64])),
        format!("vault:v2:{}", URL_SAFE_NO_PAD.encode([7u8; 72])),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/grants/sign/issuer"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": {"signature": signature}})),
            )
            .mount(&server)
            .await;
        let (transit, key, binding) = backend(&server, KeyCapability::JwsSigning)?;
        let refused = transit
            .sign_jws(&key, KeyVersion::new(2)?, &input()?, &binding)
            .await
            .err()
            .ok_or("a mismatched signature was accepted")?;
        assert_eq!(refused.category(), KeyOperationError::InternalFailure);
    }
    Ok(())
}

#[tokio::test]
async fn a_refused_sign_is_a_provider_denial() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/grants/sign/issuer"))
        .respond_with(ResponseTemplate::new(400))
        .mount(&server)
        .await;
    let (transit, key, binding) = backend(&server, KeyCapability::JwsSigning)?;
    let refused = transit
        .sign_jws(&key, KeyVersion::new(9)?, &input()?, &binding)
        .await
        .err()
        .ok_or("an unknown version signed")?;
    assert_eq!(
        refused.category(),
        KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied)
    );
    Ok(())
}

#[tokio::test]
async fn a_server_error_for_a_version_that_may_not_sign_is_a_denial_not_an_outage()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/grants/sign/issuer"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/grants/keys/issuer"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": {
            "type": "ecdsa-p256",
            "min_encryption_version": 2,
            "keys": {
                "1": {"public_key": PEM, "creation_time": "2026-12-01T00:00:00Z"},
                "2": {"public_key": PEM, "creation_time": "2026-12-02T00:00:00Z"},
            }
        }})))
        .mount(&server)
        .await;
    let (transit, key, binding) = backend(&server, KeyCapability::JwsSigning)?;
    // Above the latest version, below the signing floor, and one that may sign.
    for (version, expected) in [
        (3, KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied)),
        (1, KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied)),
        (2, KeyOperationError::ProviderUnavailable),
    ] {
        let refused = transit
            .sign_jws(&key, KeyVersion::new(version)?, &input()?, &binding)
            .await
            .err()
            .ok_or("a failed sign returned a signature")?;
        assert_eq!(refused.category(), expected);
    }
    Ok(())
}

/// Pauses the key as it answers, as an operator would mid-request.
struct PauseThenRespond {
    view: TestView,
    paused: KeyBinding,
    response: ResponseTemplate,
}

impl wiremock::Respond for PauseThenRespond {
    fn respond(&self, _: &wiremock::Request) -> ResponseTemplate {
        // A failed set leaves the key enabled, which the test then reports.
        let _ = self.view.set(self.paused.clone());
        self.response.clone()
    }
}

/// Pauses the fixture's key as the provider answers with `response`.
fn pause_then((transit, key, binding): &SigningFixture, response: ResponseTemplate) -> PauseThenRespond {
    PauseThenRespond {
        view: transit.admission.clone(),
        paused: key_binding_with(
            key,
            binding,
            KeyState::Active,
            KeyAdmission::Paused,
            KeyBackendLifecycle::Active,
            KeyCapability::JwsSigning,
        ),
        response,
    }
}

#[tokio::test]
async fn a_key_paused_during_the_read_is_not_published() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let fixture = backend(&server, KeyCapability::JwsSigning)?;
    Mock::given(method("GET"))
        .and(path("/v1/grants/keys/issuer"))
        .respond_with(pause_then(
            &fixture,
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": {
                "type": "ecdsa-p256",
                "keys": {"1": {"public_key": PEM, "creation_time": "2026-12-01T00:00:00Z"}}
            }})),
        ))
        .expect(1)
        .mount(&server)
        .await;
    let (transit, key, binding) = fixture;
    let refused = transit
        .verification_keys(&key, &binding)
        .await
        .err()
        .ok_or("a key paused mid-read was published")?;
    assert!(matches!(refused.category(), KeyOperationError::KeyUseDenied(_)));
    Ok(())
}

#[tokio::test]
async fn a_key_paused_during_a_failed_sign_is_not_probed() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let fixture = backend(&server, KeyCapability::JwsSigning)?;
    Mock::given(method("POST"))
        .and(path("/v1/grants/sign/issuer"))
        .respond_with(pause_then(&fixture, ResponseTemplate::new(500)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let (transit, key, binding) = fixture;
    let refused = transit
        .sign_jws(&key, KeyVersion::new(1)?, &input()?, &binding)
        .await
        .err()
        .ok_or("a failed sign returned a signature")?;
    assert!(matches!(refused.category(), KeyOperationError::KeyUseDenied(_)));
    Ok(())
}

#[tokio::test]
async fn an_unavailable_provider_is_an_outage_without_a_second_request() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/grants/sign/issuer"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let (transit, key, binding) = backend(&server, KeyCapability::JwsSigning)?;
    let refused = transit
        .sign_jws(&key, KeyVersion::new(1)?, &input()?, &binding)
        .await
        .err()
        .ok_or("a sealed provider signed")?;
    assert_eq!(refused.category(), KeyOperationError::ProviderUnavailable);
    Ok(())
}

#[tokio::test]
async fn a_wrapping_key_never_reaches_the_provider_to_sign() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&server)
        .await;
    let (transit, key, binding) = backend(&server, KeyCapability::EnvelopeWrapping)?;
    let refused = transit
        .sign_jws(&key, KeyVersion::new(1)?, &input()?, &binding)
        .await
        .err()
        .ok_or("a wrapping key signed")?;
    assert_eq!(refused.category(), KeyOperationError::UnsupportedCapability);
    Ok(())
}

#[tokio::test]
async fn published_keys_come_back_oldest_first_and_only_for_p256() -> Result<(), Box<dyn std::error::Error>> {
    // Two real SPKI encodings are not needed to test ordering and parsing.
    let pem = "-----BEGIN PUBLIC KEY-----\nAAEC\nAwQ=\n-----END PUBLIC KEY-----\n";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/grants/keys/issuer"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": {
            "type": "ecdsa-p256",
            "keys": {
                "10": {"public_key": pem, "creation_time": "2026-12-09T10:00:00.5-08:00", "name": "P-256"},
                "2": {"public_key": pem, "creation_time": "2026-12-01T00:00:00Z", "name": "P-256"},
            }
        }})))
        .mount(&server)
        .await;
    let (transit, key, binding) = backend(&server, KeyCapability::JwsSigning)?;
    let keys = transit.verification_keys(&key, &binding).await?;
    assert_eq!(
        keys.iter().map(|key| key.version().get()).collect::<Vec<_>>(),
        vec![2, 10]
    );
    assert_eq!(keys[0].spki_der(), [0, 1, 2, 3, 4]);
    assert_eq!(
        keys[1].created_at(),
        SystemTime::UNIX_EPOCH + Duration::from_millis(1_796_839_200_500)
    );

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/grants/keys/issuer"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"data": {"type": "rsa-2048", "keys": {}}})),
        )
        .mount(&server)
        .await;
    let (transit, key, binding) = backend(&server, KeyCapability::JwsSigning)?;
    let refused = transit
        .verification_keys(&key, &binding)
        .await
        .err()
        .ok_or("a non-P-256 key was published")?;
    assert_eq!(refused.category(), KeyOperationError::UnsupportedCapability);
    Ok(())
}

#[tokio::test]
async fn real_openbao_signing_conformance() -> Result<(), Box<dyn std::error::Error>> {
    let container = start_tied(|| {
        GenericImage::new("openbao/openbao", "2.6.2")
            .with_exposed_port(8200.tcp())
            .with_wait_for(WaitFor::message_on_stdout("Root Token:"))
            .with_env_var("BAO_DEV_ROOT_TOKEN_ID", "test-token")
            .with_cmd(["server", "-dev", "-dev-listen-address=0.0.0.0:8200"])
    })
    .await?;
    let address = format!(
        "http://{}:{}",
        container.get_host().await?,
        published_port(&container, 8200).await
    );
    let token = "test-token";
    let client = reqwest::Client::new();
    let admin = |method: reqwest::Method, resource: &str| {
        client
            .request(method, format!("{address}/v1/{resource}"))
            .header("X-Vault-Token", token)
    };
    admin(reqwest::Method::POST, "sys/mounts/grants")
        .json(&serde_json::json!({"type": "transit"}))
        .send()
        .await?
        .error_for_status()?;
    for name in ["issuer", "other"] {
        admin(reqwest::Method::POST, &format!("grants/keys/{name}"))
            .json(&serde_json::json!({"type": "ecdsa-p256"}))
            .send()
            .await?
            .error_for_status()?;
    }
    admin(reqwest::Method::POST, "grants/keys/issuer/rotate")
        .send()
        .await?
        .error_for_status()?;

    let key = KeyRef::new("grant-key")?;
    let other_key = KeyRef::new("other-grant-key")?;
    let binding = signing_binding("tenant")?;
    let view = TestView::default();
    view.set(signing_key(&key, &binding, KeyCapability::JwsSigning))?;
    view.set(signing_key(&other_key, &binding, KeyCapability::JwsSigning))?;
    let mut transit = OpenBaoTransit::new(
        Url::parse(&address)?,
        Zeroizing::new(token.to_owned()),
        Duration::from_secs(5),
        view,
    )?;
    transit.bind_key(key.clone(), "grants".into(), "issuer".into())?;
    transit.bind_key(other_key.clone(), "grants".into(), "other".into())?;

    let published = transit.verification_keys(&key, &binding).await?;
    assert_eq!(
        published.iter().map(|key| key.version().get()).collect::<Vec<_>>(),
        vec![1, 2]
    );
    check_signing_conformance(
        &transit,
        &key,
        &other_key,
        &binding,
        &signing_binding("other-tenant")?,
        AdapterError::category,
    )
    .await?;

    // A trimmed-away version is gone for signing and for publication.
    admin(reqwest::Method::POST, "grants/keys/issuer/config")
        .json(&serde_json::json!({"min_decryption_version": 2, "min_encryption_version": 2}))
        .send()
        .await?
        .error_for_status()?;
    // Below the floor but not yet trimmed: still published, and refused for
    // signing as a denial rather than an outage.
    let refused = transit
        .sign_jws(&key, KeyVersion::new(1)?, &input()?, &binding)
        .await
        .err()
        .ok_or("a version below the signing floor signed")?;
    assert_eq!(
        refused.category(),
        KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied)
    );
    admin(reqwest::Method::POST, "grants/keys/issuer/trim")
        .json(&serde_json::json!({"min_available_version": 2}))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        transit
            .verification_keys(&key, &binding)
            .await?
            .iter()
            .map(|key| key.version().get())
            .collect::<Vec<_>>(),
        vec![2]
    );
    let refused = transit
        .sign_jws(&key, KeyVersion::new(1)?, &input()?, &binding)
        .await
        .err()
        .ok_or("a trimmed version signed")?;
    assert_eq!(
        refused.category(),
        KeyOperationError::KeyUseDenied(KeyUseDenialReason::ProviderDenied)
    );
    Ok(())
}
