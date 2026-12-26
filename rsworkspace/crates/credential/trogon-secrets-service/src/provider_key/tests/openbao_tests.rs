//! Real OpenBao decides which version is active and who may write one, so a fake cannot vouch for either.

use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use trogon_secret_store::{
    OpenBaoChildTokens, OpenBaoMount, OpenBaoPolicyName, OpenBaoReleaseReader, OpenBaoTokenRole,
};

use super::*;
use crate::{CredentialReleaseError, DenialReason, SealedRelease};

const ENDPOINTS: [ProviderEndpoint; 5] = [
    ProviderEndpoint::OpenAi,
    ProviderEndpoint::BedrockUsEast1,
    ProviderEndpoint::AnthropicMessages,
    ProviderEndpoint::GoogleGemini,
    ProviderEndpoint::GoogleVertex,
];

const LOGIN_POLICY: &str = "secrets_service_login";
/// The checked-in login policy lets the reader mint child tokens through this role only.
const RELEASE_ROLE: &str = "secrets_service_release";
const RELEASE_POLICY: &str = "secrets_service_release_read";

/// OpenBao with the reviewed writer and reader policies, and the protected enrollment history.
struct Custody {
    openbao: OpenBaoFixture,
    http: Client,
    writer: OpenBaoSecretStore,
    writer_token: String,
    reader: OpenBaoReleaseReader,
    history: History,
    _nats: JetStreamTestServer,
}

impl Custody {
    async fn start() -> Self {
        let (nats, history, _stream) = setup().await;
        let openbao = OpenBaoFixture::start().await;
        let http = Client::new();
        let writer_token = scoped_token(
            &http,
            &openbao.address,
            "provider-enrollment",
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../../devops/openbao/policies/static-secret-write.hcl"
            )),
        )
        .await
        .to_string();
        let writer =
            OpenBaoSecretStore::new(&openbao.address, &writer_token, OpenBaoTransport::PlaintextAllowed).unwrap();
        let reader = release_reader(&http, &openbao).await;
        Self {
            writer,
            writer_token,
            reader,
            http,
            openbao,
            history,
            _nats: nats,
        }
    }

    /// Enroll a new key for one reviewed endpoint and serve it through the release core.
    async fn enroll(&self, endpoint: ProviderEndpoint) -> EnrolledKey {
        let tenant = tenant();
        let plan = parse(&Plan::generate(tenant.as_str(), OWNER, endpoint).unwrap());
        let policy = policies(&plan.policy_document().unwrap());
        let held = owners(&tenant);
        let slot = plan.authorize(&held, &policy).unwrap();
        self.history.enroll(&slot, &self.writer, material()).await.unwrap();
        let audit = RecordingReleaseAudit::new();
        let sealer = XkeySealer::from_seed(&SecretString::new(XKey::new().seed().unwrap()).unwrap()).unwrap();
        let release = CredentialRelease::new(
            held,
            policy,
            InMemoryCredentialStates::default(),
            self.reader.clone(),
            audit.clone(),
            sealer,
            SystemClock,
        )
        .with_static_history(self.history.clone());
        EnrolledKey {
            endpoint,
            tenant,
            key: slot.key,
            audit,
            release,
        }
    }

    fn data_url(&self, key: &trogon_credential_domain::CredentialKey) -> String {
        format!(
            "{}/v1/secret/data/trogonai/{OWNER}/static-secrets/{}",
            self.openbao.address,
            key.credential_id()
        )
    }

    /// Replace the active version, as an operator does outside the enrollment writer.
    async fn replace(&self, key: &EnrolledKey, token: &str) -> StatusCode {
        self.http
            .post(self.data_url(&key.key))
            .header("X-Vault-Token", token)
            .json(&json!({"options": {"cas": 1}, "data": {"value": material().as_str()}}))
            .send()
            .await
            .unwrap()
            .status()
    }

    async fn retire(&self, key: &EnrolledKey) -> StatusCode {
        self.http
            .delete(self.data_url(&key.key))
            .header("X-Vault-Token", self.openbao.admin.as_str())
            .send()
            .await
            .unwrap()
            .status()
    }
}

/// Log in the reader the service runs with, holding only its checked-in policies.
async fn release_reader(http: &Client, openbao: &OpenBaoFixture) -> OpenBaoReleaseReader {
    let call = async |path: &str, body: Value| {
        let response = http
            .post(format!("{}/v1/{path}", openbao.address))
            .header("X-Vault-Token", openbao.admin.as_str())
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        response.json::<Value>().await.unwrap_or_default()
    };
    call("sys/auth/approle", json!({"type": "approle"})).await;
    for (policy, rules) in [
        (
            LOGIN_POLICY,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../../devops/openbao/policies/secrets-service-login.hcl"
            )),
        ),
        (
            RELEASE_POLICY,
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../../../devops/openbao/policies/secrets-service-release-read.hcl"
            )),
        ),
    ] {
        call(&format!("sys/policies/acl/{policy}"), json!({"policy": rules})).await;
    }
    call(
        &format!("auth/token/roles/{RELEASE_ROLE}"),
        json!({
            "allowed_policies": [RELEASE_POLICY],
            "orphan": false,
            "renewable": false,
            "token_no_default_policy": true,
            "token_explicit_max_ttl": "30s",
        }),
    )
    .await;
    let role = "auth/approle/role/secrets-service";
    call(
        role,
        json!({"token_policies": [LOGIN_POLICY], "token_no_default_policy": true, "token_ttl": "600s"}),
    )
    .await;
    let role_id: Value = http
        .get(format!("{}/v1/{role}/role-id", openbao.address))
        .header("X-Vault-Token", openbao.admin.as_str())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let secret_id = call(&format!("{role}/secret-id"), json!({})).await;
    let fs = Arc::new(MemFs::new());
    let path = std::env::temp_dir().join("openbao-secret-id");
    fs.insert(&path, secret_id["data"]["secret_id"].as_str().unwrap());
    let approle = OpenBaoAppRole::from_secret_id_file(role_id["data"]["role_id"].as_str().unwrap(), &path, fs).unwrap();
    OpenBaoReleaseReader::login(
        &openbao.address,
        OpenBaoTransport::PlaintextAllowed,
        OpenBaoMount::default(),
        approle,
        OpenBaoChildTokens::new(
            OpenBaoTokenRole::new(RELEASE_ROLE).unwrap(),
            OpenBaoPolicyName::new(RELEASE_POLICY).unwrap(),
        ),
    )
    .await
    .unwrap()
}

struct EnrolledKey {
    endpoint: ProviderEndpoint,
    tenant: TenantAccount,
    key: trogon_credential_domain::CredentialKey,
    audit: RecordingReleaseAudit,
    release: CredentialRelease<
        StaticTenantOwners,
        StaticReleasePolicies,
        InMemoryCredentialStates,
        OpenBaoReleaseReader,
        RecordingReleaseAudit,
        XkeySealer,
        SystemClock,
    >,
}

impl EnrolledKey {
    async fn release(
        &self,
        runtime: &str,
        header: &str,
        version: Option<CredentialVersion>,
    ) -> Result<SealedRelease, CredentialReleaseError> {
        let request = ReleaseRequest::new(
            self.tenant.clone(),
            RuntimeServiceId::new(runtime).unwrap(),
            self.key.clone(),
            ReleaseDestination::new(
                ReleaseHost::new(self.endpoint.host()).unwrap(),
                NonZeroU16::new(443).unwrap(),
            ),
            InjectionLocation::header(header).unwrap(),
            AuditCorrelationId::new(runtime).unwrap(),
        )
        .requiring_static_version(StaticVersionRequirement { expected: version });
        self.release.release(&request, &XKey::new().public_key()).await
    }

    async fn release_current(&self) -> Result<SealedRelease, CredentialReleaseError> {
        self.release(
            "model-access",
            self.endpoint.release_header(),
            Some(CredentialVersion::initial()),
        )
        .await
    }

    fn denials(&self) -> Vec<&'static str> {
        self.audit
            .denials()
            .iter()
            .map(|denial| denial.reason().code())
            .collect()
    }
}

#[tokio::test]
async fn a_rotated_provider_key_is_never_released_under_its_reviewed_scheme() {
    let custody = Custody::start().await;
    for endpoint in ENDPOINTS {
        let key = custody.enroll(endpoint).await;
        assert!(
            key.release_current().await.unwrap().static_version_attested(),
            "{endpoint:?}"
        );

        // The enrollment writer may create a key but not replace one.
        assert_eq!(
            custody.replace(&key, &custody.writer_token).await,
            StatusCode::FORBIDDEN,
            "{endpoint:?}"
        );
        assert!(key.release_current().await.is_ok(), "{endpoint:?}");

        assert!(custody.replace(&key, &custody.openbao.admin).await.is_success());
        let initial = CredentialVersion::initial();
        for runtime in ["model-access", "model-validator"] {
            for version in [Some(initial), Some(initial.next()), None] {
                let released = key.release(runtime, endpoint.release_header(), version).await;
                assert!(
                    matches!(released, Err(CredentialReleaseError::Denied)),
                    "{endpoint:?} {runtime} {version:?}"
                );
            }
        }
        assert_eq!(
            key.denials(),
            [DenialReason::StaticVersionMismatch.code(); 6],
            "{endpoint:?}"
        );
        assert_eq!(key.audit.releases().len(), 2, "{endpoint:?}");
    }
}

#[tokio::test]
async fn a_retired_provider_key_is_never_released_and_its_policy_admits_only_the_reviewed_use() {
    let custody = Custody::start().await;
    for endpoint in ENDPOINTS {
        let key = custody.enroll(endpoint).await;
        let header = endpoint.release_header();
        let version = Some(CredentialVersion::initial());
        for (runtime, header, reason) in ["authorization", "x-api-key", "x-goog-api-key"]
            .into_iter()
            .filter(|other| *other != header)
            .map(|other| ("model-access", other, "policy_refused_injection_location"))
            .chain([("another-service", header, "policy_refused_runtime_service")])
        {
            assert!(
                matches!(
                    key.release(runtime, header, version).await,
                    Err(CredentialReleaseError::Denied)
                ),
                "{endpoint:?} {runtime} {header}"
            );
            assert_eq!(key.denials().last(), Some(&reason), "{endpoint:?}");
        }
        assert!(key.audit.releases().is_empty(), "{endpoint:?}");
        assert!(key.release_current().await.is_ok(), "{endpoint:?}");

        assert!(custody.retire(&key).await.is_success());
        assert!(
            matches!(key.release_current().await, Err(CredentialReleaseError::Denied)),
            "{endpoint:?}"
        );
        assert_eq!(
            key.denials().last(),
            Some(&DenialReason::VersionUnreadable.code()),
            "{endpoint:?}"
        );
        assert_eq!(key.audit.releases().len(), 1, "{endpoint:?}");
    }
}
