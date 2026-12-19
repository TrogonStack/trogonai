use base64::{Engine as _, engine::general_purpose::STANDARD};
use testcontainers_modules::testcontainers::{
    ContainerAsync, GenericImage, ImageExt,
    core::{IntoContainerPort, WaitFor},
};
use trogon_nats::test_support::start_tied;
use trogon_secret_store::{
    OpenBaoSecretStore, OpenBaoTransport, SecretStoreCreateTokenSet, TokenSetCreatePolicy, TokenSetRef,
};
use trogon_std::SecretString;
use zeroize::Zeroizing;

const OPENBAO_IMAGE: &str = "openbao/openbao";
const OPENBAO_IMAGE_TAG: &str = "2.5.5";
const OPENBAO_DEV_ROOT_TOKEN: &str = "dev-only-token";
const OPENBAO_PORT: u16 = 8200;

pub(crate) type OpenBaoContainer = Option<ContainerAsync<GenericImage>>;

pub(crate) struct OpenBaoFixture {
    pub(crate) container: OpenBaoContainer,
    #[allow(dead_code)] // Used by the broker acceptance fixtures.
    pub(crate) admin: Zeroizing<String>,
    pub(crate) address: String,
    pub(crate) store: OpenBaoSecretStore,
}

impl OpenBaoFixture {
    pub(crate) async fn start() -> Self {
        let container = start_tied(|| {
            GenericImage::new(OPENBAO_IMAGE, OPENBAO_IMAGE_TAG)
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
        })
        .await
        .expect("start OpenBao testcontainer");
        let host = container.get_host().await.expect("OpenBao host");
        let port = container.get_host_port_ipv4(OPENBAO_PORT).await.expect("OpenBao port");
        let address = format!("http://{host}:{port}");
        let mut fixture = Self::at(address, Zeroizing::new(OPENBAO_DEV_ROOT_TOKEN.to_owned()));
        fixture.container = Some(container);
        fixture
    }

    pub(crate) fn at(address: String, admin: Zeroizing<String>) -> Self {
        let store = OpenBaoSecretStore::new(&address, admin.as_str(), OpenBaoTransport::PlaintextAllowed)
            .expect("OpenBao store");
        Self {
            container: None,
            admin,
            address,
            store,
        }
    }

    /// Provisions through the same token-set port refresh and recovery use.
    #[allow(dead_code)]
    pub(crate) async fn provision(&self, token_set: &TokenSetRef, sealed: &[u8]) -> TokenSetRef {
        self.try_provision(token_set, sealed)
            .await
            .expect("create token-set value")
    }

    pub(crate) async fn try_provision(&self, token_set: &TokenSetRef, sealed: &[u8]) -> Result<TokenSetRef, ()> {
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
            .map_err(|_| ())?;
        (&written == token_set).then_some(written).ok_or(())
    }
}

#[allow(dead_code)]
pub(crate) async fn scoped_token(
    client: &reqwest::Client,
    address: &str,
    policy: &str,
    rules: &str,
) -> Zeroizing<String> {
    scoped_token_with_admin(
        client,
        address,
        OPENBAO_DEV_ROOT_TOKEN,
        std::time::Duration::from_secs(600),
        policy,
        rules,
    )
    .await
    .expect("create scoped token")
}

pub(crate) async fn scoped_token_with_admin(
    client: &reqwest::Client,
    address: &str,
    admin: &str,
    lifetime: std::time::Duration,
    policy: &str,
    rules: &str,
) -> Result<Zeroizing<String>, ()> {
    client
        .put(format!("{address}/v1/sys/policies/acl/{policy}"))
        .header("X-Vault-Token", admin)
        .json(&serde_json::json!({"policy": rules}))
        .send()
        .await
        .map_err(|_| ())?
        .error_for_status()
        .map_err(|_| ())?;
    #[derive(serde::Deserialize)]
    struct Auth {
        client_token: SecretString,
    }

    #[derive(serde::Deserialize)]
    struct Issued {
        auth: Auth,
    }

    let response: Issued = client
        .post(format!("{address}/v1/auth/token/create"))
        .header("X-Vault-Token", admin)
        .json(&serde_json::json!({"policies": [policy], "no_default_policy": true, "ttl": lifetime.as_secs(), "renewable": false}))
        .send()
        .await
        .map_err(|_| ())?
        .error_for_status()
        .map_err(|_| ())?
        .json()
        .await
        .map_err(|_| ())?;
    Ok(Zeroizing::new(response.auth.client_token.as_str().to_owned()))
}

#[allow(dead_code)]
pub(crate) async fn provision_transit(client: &reqwest::Client, address: &str) {
    provision_transit_with_admin(client, address, OPENBAO_DEV_ROOT_TOKEN).await;
}

pub(crate) async fn provision_transit_with_admin(client: &reqwest::Client, address: &str, admin: &str) {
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
            .header("X-Vault-Token", admin)
            .json(&payload)
            .send()
            .await
            .expect("configure local Transit")
            .error_for_status()
            .expect("accept local Transit configuration");
    }
}
