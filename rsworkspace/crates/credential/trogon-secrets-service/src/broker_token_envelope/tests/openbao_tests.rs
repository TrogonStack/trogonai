use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use testcontainers_modules::testcontainers::{
    GenericImage, ImageExt,
    core::{IntoContainerPort, WaitFor},
};
use trogon_key_management::{
    KeyAdmission, KeyAdmissionView, KeyBackendLifecycle, KeyBinding, KeyCapability, KeyOperationError, KeyState,
};
use trogon_key_management_openbao::{ExecuteHttp, OpenBaoTransit, no_redirect_client};
use trogon_nats::test_support::{published_port, start_tied};

use super::*;

struct Admission {
    tenant: TenantId,
    purpose: KeyPurpose,
    paused: Arc<AtomicBool>,
}

impl KeyAdmissionView for Admission {
    async fn binding(&self, key: &KeyRef) -> Result<KeyBinding, KeyOperationError> {
        let admission = if self.paused.load(Ordering::SeqCst) {
            KeyAdmission::Paused
        } else {
            KeyAdmission::Enabled
        };
        Ok(KeyBinding::new(
            key.clone(),
            self.tenant.clone(),
            self.purpose.clone(),
            KeyState::Active,
            admission,
            KeyBackendLifecycle::Active,
            vec![KeyCapability::EnvelopeWrapping],
        ))
    }
}

struct PauseAfterDecrypt {
    client: reqwest::Client,
    armed: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
}

impl ExecuteHttp for PauseAfterDecrypt {
    type Error = reqwest::Error;

    async fn execute(&self, request: reqwest::Request) -> Result<reqwest::Response, Self::Error> {
        let decrypt = request.url().path() == "/v1/token-set-test/decrypt/customer";
        let response = self.client.execute(request).await?;
        if decrypt && response.status().is_success() && self.armed.swap(false, Ordering::SeqCst) {
            self.paused.store(true, Ordering::SeqCst);
        }
        Ok(response)
    }
}

#[tokio::test]
async fn live_openbao_envelope_refuses_a_pause_during_unwrap() -> Result<(), Box<dyn std::error::Error>> {
    let container = start_tied(|| {
        GenericImage::new("openbao/openbao", "2.6.2")
            .with_exposed_port(8200.tcp())
            .with_wait_for(WaitFor::message_on_stdout("Root Token:"))
            .with_env_var("BAO_DEV_ROOT_TOKEN_ID", "fixture-token")
            .with_cmd(["server", "-dev", "-dev-listen-address=0.0.0.0:8200"])
    })
    .await?;
    let address = format!(
        "http://{}:{}",
        container.get_host().await?,
        published_port(&container, 8200).await
    );
    let client = no_redirect_client()?;
    let token = Zeroizing::new("fixture-token".to_owned());
    for (route, payload) in [
        ("/v1/sys/mounts/token-set-test", serde_json::json!({"type": "transit"})),
        (
            "/v1/token-set-test/config/keys",
            serde_json::json!({"disable_upsert": true}),
        ),
        (
            "/v1/token-set-test/keys/sealing",
            serde_json::json!({"type": "aes256-gcm96"}),
        ),
        (
            "/v1/token-set-test/keys/customer",
            serde_json::json!({"type": "aes256-gcm96"}),
        ),
    ] {
        client
            .post(format!("{address}{route}"))
            .header("X-Vault-Token", token.as_str())
            .json(&payload)
            .send()
            .await?
            .error_for_status()?;
    }

    let armed = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let mut transit = OpenBaoTransit::with_http(
        PauseAfterDecrypt {
            client,
            armed: armed.clone(),
            paused: paused.clone(),
        },
        reqwest::Url::parse(&address)?,
        token,
        Duration::from_secs(5),
        Admission {
            tenant: TenantId::new(TENANT)?,
            purpose: KeyPurpose::new("sealing")?,
            paused: paused.clone(),
        },
    )?;
    let key_ref = KeyRef::new("token-set-key")?;
    transit.bind_key(key_ref.clone(), "token-set-test".to_owned(), "sealing".to_owned())?;
    let customer_key_ref = KeyRef::new("customer-token-set-key")?;
    transit.bind_key(
        customer_key_ref.clone(),
        "token-set-test".to_owned(),
        "customer".to_owned(),
    )?;
    transit.validate_mount("token-set-test").await?;
    let envelope = KsmTokenSetEnvelope::new(
        FixedKeySeries {
            key_ref,
            generation: 1,
            customer_key_ref: Some(customer_key_ref),
        },
        transit,
    );
    let binding = binding(TENANT, CredentialPurpose::Live, 1);
    let content = plaintext(1);
    let sealed = envelope
        .seal(&content, &binding, &correlation())
        .await
        .expect("seal with OpenBao");
    let opened = envelope
        .open(&sealed, &binding, &correlation())
        .await
        .expect("open with OpenBao");
    assert!(opened.access_token.as_str() == content.access_token.as_str());

    armed.store(true, Ordering::SeqCst);
    assert!(matches!(
        envelope.open(&sealed, &binding, &correlation()).await,
        Err(TokenSetOpenError::KeyDenied)
    ));
    assert!(paused.load(Ordering::SeqCst));
    Ok(())
}
