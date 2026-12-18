use base64::{Engine as _, engine::general_purpose::STANDARD};
use testcontainers_modules::testcontainers::{
    ContainerAsync, GenericImage, ImageExt,
    core::{IntoContainerPort, WaitFor},
};
use trogon_nats::test_support::StartTied;
use trogon_secret_store::{
    OpenBaoSecretStore, OpenBaoTransport, SecretStoreCreateTokenSet, TokenSetCreatePolicy, TokenSetRef,
};
use trogon_std::SecretString;
use zeroize::Zeroizing;

const OPENBAO_IMAGE: &str = "openbao/openbao";
const OPENBAO_IMAGE_TAG: &str = "2.5.5";
const OPENBAO_DEV_ROOT_TOKEN: &str = "dev-only-token";
const OPENBAO_PORT: u16 = 8200;

pub(crate) struct OpenBaoFixture {
    _container: ContainerAsync<GenericImage>,
    pub(crate) address: String,
    pub(crate) store: OpenBaoSecretStore,
}

impl OpenBaoFixture {
    pub(crate) async fn start() -> Self {
        let container = GenericImage::new(OPENBAO_IMAGE, OPENBAO_IMAGE_TAG)
            .with_wait_for(WaitFor::message_on_stdout(
                "Development mode should NOT be used in production",
            ))
            .with_exposed_port(OPENBAO_PORT.tcp())
            .with_cmd(vec![
                "server",
                "-dev",
                &format!("-dev-root-token-id={OPENBAO_DEV_ROOT_TOKEN}"),
                "-dev-listen-address=0.0.0.0:8200",
            ])
            .start_tied()
            .await
            .expect("start OpenBao testcontainer");
        let host = container.get_host().await.expect("OpenBao host");
        let port = container.get_host_port_ipv4(OPENBAO_PORT).await.expect("OpenBao port");
        let address = format!("http://{host}:{port}");
        let store = OpenBaoSecretStore::new(&address, OPENBAO_DEV_ROOT_TOKEN, OpenBaoTransport::PlaintextAllowed)
            .expect("OpenBao store");
        Self {
            _container: container,
            address,
            store,
        }
    }

    /// Provisions through the same token-set port refresh and recovery use.
    pub(crate) async fn provision(&self, token_set: &TokenSetRef, sealed: &[u8]) -> TokenSetRef {
        let correlation =
            trogon_credential_domain::AuditCorrelationId::new("openbao-token-set-test").expect("correlation");
        let written = self
            .store
            .create_token_set(
                token_set.locator(),
                SecretString::new(STANDARD.encode(sealed)).expect("stored value"),
                TokenSetCreatePolicy::Live,
                &correlation,
            )
            .await
            .expect("create token-set value");
        assert_eq!(&written, token_set);
        written
    }
}

pub(crate) async fn scoped_token(
    client: &reqwest::Client,
    address: &str,
    policy: &str,
    rules: &str,
) -> Zeroizing<String> {
    client
        .put(format!("{address}/v1/sys/policies/acl/{policy}"))
        .header("X-Vault-Token", OPENBAO_DEV_ROOT_TOKEN)
        .json(&serde_json::json!({"policy": rules}))
        .send()
        .await
        .expect("write local OpenBao policy")
        .error_for_status()
        .expect("accept local OpenBao policy");
    let response: serde_json::Value = client
        .post(format!("{address}/v1/auth/token/create"))
        .header("X-Vault-Token", OPENBAO_DEV_ROOT_TOKEN)
        .json(&serde_json::json!({"policies": [policy], "no_default_policy": true, "ttl": "10m"}))
        .send()
        .await
        .expect("request local scoped token")
        .error_for_status()
        .expect("issue local scoped token")
        .json()
        .await
        .expect("decode local scoped token response");
    Zeroizing::new(
        response
            .pointer("/auth/client_token")
            .and_then(serde_json::Value::as_str)
            .expect("scoped token field")
            .to_owned(),
    )
}

pub(crate) async fn provision_transit(client: &reqwest::Client, address: &str) {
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
    ] {
        client
            .post(format!("{address}{route}"))
            .header("X-Vault-Token", OPENBAO_DEV_ROOT_TOKEN)
            .json(&payload)
            .send()
            .await
            .expect("configure local Transit")
            .error_for_status()
            .expect("accept local Transit configuration");
    }
}
