//! Process acceptance for the reviewed static provider routes: the secrets
//! service binary releasing keys it holds in OpenBao KV, with the credential
//! and audit histories in JetStream.
//!
//! The release policies are the ones `provider-key policy` prints. Enrollment
//! runs in the test process because `provider-key enroll` requires TLS. No
//! provider is called.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[allow(dead_code)]
#[path = "support/openbao.rs"]
mod openbao_fixture;

use std::num::{NonZeroU16, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use async_nats::RequestErrorKind;
use async_nats::jetstream::{self, stream};
use bytes::Bytes;
use nkeys::{KeyPair, XKey};
use openbao_fixture::{OpenBaoFixture, scoped_token};
use reqwest::Method;
use serde_json::{Value, json};
use trogon_audit::ensure_audit_streams;
use trogon_credential_domain::{
    AuditCorrelationId, CredentialKey, CredentialVersion, InjectionLocation, ReleaseHost, RuntimeServiceId,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_secret_store::{OpenBaoSecretStore, OpenBaoTransport};
use trogon_secrets_client::{
    ReleaseClient, ReleaseClientConfig, ReleaseDestination, ReleaseError, ReleaseRequest, ReleasedValue,
    RuntimeService, ServiceXkey, TenantAccount,
};
use trogon_secrets_service::provider_key::enroll_planned;
use trogon_secrets_service::{StaticReleasePolicies, StaticTenantOwners};
use trogon_std::SecretString;
use trogon_std::fs::SystemFs;
use trogon_std::time::SystemClock;
use uuid::Uuid;

const BINARY: &str = env!("CARGO_BIN_EXE_trogon-secrets-service");
const PROJECT: &str = "project-1";
const MODEL_ACCESS: &str = "model-access";
const MODEL_VALIDATOR: &str = "model-validator";
const HISTORY_STREAM: &str = "MODEL_ACCESS_CREDENTIALS";
const HISTORY_SUBJECTS: &str = "model-access.events.credentials.>";
const AUDIT_STREAM: &str = "AUDIT";
const TOKEN_ROLE: &str = "secrets_service_release";
const READ_POLICY: &str = "secrets_service_release_read";
const LOGIN_POLICY: &str = "secrets_service_login";
const APPROLE: &str = "secrets-service";
const WITHIN: Duration = Duration::from_secs(30);

/// One reviewed endpoint: what `provider-key` calls it, where its key may go
/// and in which header.
struct Route {
    endpoint: &'static str,
    host: &'static str,
    header: &'static str,
    other_header: &'static str,
}

const ROUTES: [Route; 5] = [
    Route {
        endpoint: "openai",
        host: "api.openai.com",
        header: "authorization",
        other_header: "x-api-key",
    },
    Route {
        endpoint: "bedrock-us-east-1",
        host: "bedrock-runtime.us-east-1.amazonaws.com",
        header: "authorization",
        other_header: "x-goog-api-key",
    },
    Route {
        endpoint: "anthropic-messages",
        host: "api.anthropic.com",
        header: "x-api-key",
        other_header: "authorization",
    },
    Route {
        endpoint: "google-gemini",
        host: "generativelanguage.googleapis.com",
        header: "x-goog-api-key",
        other_header: "authorization",
    },
    Route {
        endpoint: "google-vertex",
        host: "us-central1-aiplatform.googleapis.com",
        header: "authorization",
        other_header: "x-goog-api-key",
    },
];

struct Enrolled {
    route: &'static Route,
    key: CredentialKey,
    value: String,
}

impl Enrolled {
    fn data_path(&self, operation: &str) -> String {
        format!(
            "secret/{operation}/trogonai/{}/static-secrets/{}",
            self.key.owner_id(),
            self.key.credential_id()
        )
    }
}

struct Workspace(PathBuf);

impl Workspace {
    fn create() -> Self {
        let path = std::env::temp_dir().join(format!("trogon-static-release-{}", Uuid::new_v4().simple()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Service(Child);

impl Service {
    async fn stop(mut self) {
        let signalled = Command::new("kill")
            .args(["-TERM", &self.0.id().to_string()])
            .status()
            .unwrap();
        assert!(signalled.success());
        let status = tokio::time::timeout(WITHIN, async {
            loop {
                if let Some(status) = self.0.try_wait().unwrap() {
                    return status;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the secrets service did not stop");
        assert!(status.success(), "{status}");
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Deployment {
    workspace: Workspace,
    nats: JetStreamTestServer,
    openbao: OpenBaoFixture,
    http: reqwest::Client,
    tenant: TenantAccount,
    service_seed: String,
    service_xkey: ServiceXkey,
    role_id: String,
}

impl Deployment {
    async fn root(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        let mut request = self
            .http
            .request(method, format!("{}/v1/{path}", self.openbao.address))
            .header("X-Vault-Token", self.openbao.admin.as_str());
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        assert!(status.is_success(), "OpenBao refused {path}: {status}");
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    async fn start() -> Self {
        let service_xkey = XKey::new();
        let mut deployment = Self {
            workspace: Workspace::create(),
            nats: JetStreamTestServer::start_with_atomic_batches().await,
            openbao: OpenBaoFixture::start().await,
            http: reqwest::Client::new(),
            tenant: TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap(),
            service_seed: service_xkey.seed().unwrap(),
            service_xkey: ServiceXkey::from_public_key(&service_xkey.public_key()).unwrap(),
            role_id: String::new(),
        };
        deployment.provision_approle().await;
        deployment.provision_streams().await;
        deployment
    }

    /// The setup `devops/openbao/policies/README.md` gives for release reads.
    async fn provision_approle(&mut self) {
        self.root(Method::POST, "sys/auth/approle", Some(json!({"type": "approle"})))
            .await;
        for (name, policy) in [
            (
                LOGIN_POLICY,
                include_str!("../../../../../devops/openbao/policies/secrets-service-login.hcl"),
            ),
            (
                READ_POLICY,
                include_str!("../../../../../devops/openbao/policies/secrets-service-release-read.hcl"),
            ),
        ] {
            self.root(
                Method::PUT,
                &format!("sys/policies/acl/{name}"),
                Some(json!({"policy": policy})),
            )
            .await;
        }
        self.root(
            Method::POST,
            &format!("auth/token/roles/{TOKEN_ROLE}"),
            Some(json!({
                "allowed_policies": [READ_POLICY],
                "orphan": false,
                "renewable": false,
                "token_no_default_policy": true,
                "token_explicit_max_ttl": "30s",
            })),
        )
        .await;
        self.root(
            Method::POST,
            &format!("auth/approle/role/{APPROLE}"),
            Some(json!({
                "token_policies": [LOGIN_POLICY],
                "token_no_default_policy": true,
                "token_ttl": "60s",
                "token_max_ttl": "120s",
            })),
        )
        .await;
        let role = self
            .root(Method::GET, &format!("auth/approle/role/{APPROLE}/role-id"), None)
            .await;
        self.role_id = role["data"]["role_id"].as_str().unwrap().to_owned();
        let secret = self
            .root(
                Method::POST,
                &format!("auth/approle/role/{APPROLE}/secret-id"),
                Some(json!({})),
            )
            .await;
        self.workspace
            .write("secret-id", secret["data"]["secret_id"].as_str().unwrap());
    }

    async fn provision_streams(&self) {
        let context = self.nats.jetstream().await;
        context
            .create_stream(stream::Config {
                name: HISTORY_STREAM.to_owned(),
                subjects: vec![HISTORY_SUBJECTS.to_owned()],
                allow_atomic_publish: true,
                deny_delete: true,
                deny_purge: true,
                ..Default::default()
            })
            .await
            .unwrap();
        ensure_audit_streams(&context, NonZeroUsize::MIN).await.unwrap();
    }

    fn provider_key(&self, args: &[&str]) -> String {
        let output = Command::new(BINARY)
            .env_clear()
            .arg("provider-key")
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "provider-key {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    /// Writes each route's plan and reviewed policy, then enrolls a fixture
    /// value with the checked-in custody writer policy.
    async fn enroll_routes(&self) -> Vec<Enrolled> {
        let plans: Vec<_> = ROUTES
            .iter()
            .map(|route| {
                let plan = self.provider_key(&[
                    "plan",
                    "--tenant",
                    self.tenant.as_str(),
                    "--project",
                    PROJECT,
                    "--endpoint",
                    route.endpoint,
                ]);
                (
                    route,
                    self.workspace.write(&format!("{}.plan.json", route.endpoint), &plan),
                )
            })
            .collect();
        let documents: Vec<_> = plans
            .iter()
            .map(|(_, plan)| self.provider_key(&["policy", "--plan", plan.to_str().unwrap()]))
            .collect();
        let policies_file = self.workspace.write("release-policies.toml", &documents.join("\n"));
        let owners_file = self.workspace.write(
            "tenant-owners.toml",
            &format!("[tenants]\n\"{}\" = [\"{PROJECT}\"]\n", self.tenant.as_str()),
        );
        let owners = StaticTenantOwners::load(&owners_file, &SystemFs).unwrap();
        let policies = StaticReleasePolicies::load(&policies_file, &SystemFs).unwrap();

        let writer_token = scoped_token(
            &self.http,
            &self.openbao.address,
            "static_secret_write",
            include_str!("../../../../../devops/openbao/policies/static-secret-write.hcl"),
        )
        .await;
        let writer = OpenBaoSecretStore::new(
            &self.openbao.address,
            writer_token.as_str(),
            OpenBaoTransport::PlaintextAllowed,
        )
        .unwrap();
        let context = self.nats.jetstream().await;
        let mut enrolled = Vec::new();
        for (route, plan) in plans {
            let value = KeyPair::new_user().public_key();
            let key = enroll_planned(
                &context,
                &writer,
                &plan,
                &owners,
                &policies,
                SecretString::new(value.clone()).unwrap(),
            )
            .await
            .unwrap();
            enrolled.push(Enrolled { route, key, value });
        }
        enrolled
    }

    async fn serve(&self, log: &Path, client: &async_nats::Client) -> Service {
        let log = std::fs::File::create(log).unwrap();
        let child = Command::new(BINARY)
            .env_clear()
            .env("NATS_URL", format!("nats://{}", self.nats.address()))
            .env("NATS_TLS_DISABLED", "yes")
            .env("OPENBAO_ADDR", &self.openbao.address)
            .env("OPENBAO_TLS_DISABLED", "1")
            .env("OPENBAO_MOUNT", "secret")
            .env("OPENBAO_ROLE_ID", &self.role_id)
            .env("OPENBAO_SECRET_ID_FILE", self.workspace.0.join("secret-id"))
            .env("OPENBAO_CHILD_TOKEN_ROLE", TOKEN_ROLE)
            .env("OPENBAO_CHILD_TOKEN_POLICY", READ_POLICY)
            .env(
                "TROGON_SECRETS_TENANT_OWNERS_FILE",
                self.workspace.0.join("tenant-owners.toml"),
            )
            .env(
                "TROGON_SECRETS_RELEASE_POLICIES_FILE",
                self.workspace.0.join("release-policies.toml"),
            )
            .env("TROGON_SECRETS_XKEY_SEED", "env://SERVICE_XKEY_SEED")
            .env("SERVICE_XKEY_SEED", &self.service_seed)
            .env("TROGON_SECRETS_AUDIT_TENANT", "acme")
            .env("TROGON_SECRETS_AUDIT_PROJECT", "platform")
            .env("TROGON_SECRETS_AUDIT_INSTANCE", "secrets-0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            .spawn()
            .unwrap();
        let mut service = Service(child);
        let probe = format!(
            "{}.secrets.v1.service.{MODEL_ACCESS}.SecretExchangeService.ResolveForRelease",
            self.tenant.as_str()
        );
        tokio::time::timeout(WITHIN, async {
            loop {
                if let Some(status) = service.0.try_wait().unwrap() {
                    panic!("the secrets service exited before serving: {status}");
                }
                match client.request(probe.clone(), Bytes::new()).await {
                    Ok(_) => return,
                    Err(error) if error.kind() == RequestErrorKind::NoResponders => {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    Err(error) => panic!("the release endpoint did not answer: {error}"),
                }
            }
        })
        .await
        .expect("the secrets service did not start serving");
        service
    }

    #[allow(clippy::too_many_arguments)]
    async fn release(
        &self,
        client: &async_nats::Client,
        runtime: &str,
        key: &CredentialKey,
        host: &str,
        header: &str,
        expected: Option<CredentialVersion>,
    ) -> Result<ReleasedValue, ReleaseError> {
        let runtime_service = RuntimeService::new(&RuntimeServiceId::new(runtime).unwrap()).unwrap();
        ReleaseClient::new(
            client.clone(),
            SystemClock,
            ReleaseClientConfig::new(runtime_service, self.service_xkey.clone()),
        )
        .release(
            &ReleaseRequest::new(
                self.tenant.clone(),
                key.clone(),
                ReleaseDestination::new(&ReleaseHost::new(host).unwrap(), NonZeroU16::new(443).unwrap()),
                InjectionLocation::header(header).unwrap(),
                AuditCorrelationId::new(Uuid::new_v4().to_string()).unwrap(),
            )
            .requiring_static_version(expected),
        )
        .await
    }

    async fn pinned_release(
        &self,
        client: &async_nats::Client,
        enrolled: &Enrolled,
    ) -> Result<ReleasedValue, ReleaseError> {
        self.release(
            client,
            MODEL_ACCESS,
            &enrolled.key,
            enrolled.route.host,
            enrolled.route.header,
            Some(CredentialVersion::initial()),
        )
        .await
    }
}

async fn assert_released(deployment: &Deployment, client: &async_nats::Client, enrolled: &Enrolled) {
    let released = deployment
        .pinned_release(client, enrolled)
        .await
        .unwrap_or_else(|error| panic!("{}: {error}", enrolled.route.endpoint));
    assert!(
        released.value().as_str() == enrolled.value,
        "{} released another value",
        enrolled.route.endpoint
    );
}

async fn assert_no_fixture_value_in(context: &jetstream::Context, values: &[String], releases: usize) {
    let mut audit = context.get_stream(AUDIT_STREAM).await.unwrap();
    let state = audit.info().await.unwrap().state.clone();
    assert!(state.messages >= releases as u64, "every release must be audited");
    for sequence in state.first_sequence..=state.last_sequence {
        let record = audit.get_raw_message(sequence).await.unwrap();
        for value in values {
            assert!(
                !record
                    .payload
                    .windows(value.len())
                    .any(|bytes| bytes == value.as_bytes()),
                "audit record {sequence} carries a key"
            );
        }
    }
}

#[tokio::test]
async fn the_service_process_releases_each_reviewed_static_route_from_openbao() {
    let deployment = Deployment::start().await;
    let enrolled = deployment.enroll_routes().await;
    let client = deployment.nats.client().await;
    let first_log = deployment.workspace.0.join("first.log");
    let service = deployment.serve(&first_log, &client).await;

    for (index, row) in enrolled.iter().enumerate() {
        let name = row.route.endpoint;
        assert_released(&deployment, &client, row).await;
        let attested = deployment
            .release(
                &client,
                MODEL_VALIDATOR,
                &row.key,
                row.route.host,
                row.route.header,
                None,
            )
            .await
            .unwrap_or_else(|error| panic!("{name} validator: {error}"));
        assert!(attested.value().as_str() == row.value, "{name} attested another value");

        let other_host = enrolled[(index + 1) % enrolled.len()].route.host;
        for (runtime, host, header) in [
            (MODEL_ACCESS, row.route.host, row.route.other_header),
            (MODEL_ACCESS, other_host, row.route.header),
            ("billing-runner", row.route.host, row.route.header),
        ] {
            let refused = deployment
                .release(
                    &client,
                    runtime,
                    &row.key,
                    host,
                    header,
                    Some(CredentialVersion::initial()),
                )
                .await;
            assert!(
                matches!(refused, Err(ReleaseError::Denied)),
                "{name} to {runtime} at {host} in {header}"
            );
        }
    }

    service.stop().await;
    let second_log = deployment.workspace.0.join("second.log");
    let service = deployment.serve(&second_log, &client).await;
    for row in &enrolled {
        assert_released(&deployment, &client, row).await;
    }

    let mut values: Vec<_> = enrolled.iter().map(|row| row.value.clone()).collect();
    for (index, row) in enrolled.iter().enumerate() {
        let name = row.route.endpoint;
        let versions = Some(json!({"versions": [1]}));
        deployment
            .root(Method::POST, &row.data_path("delete"), versions.clone())
            .await;
        assert!(
            deployment.pinned_release(&client, row).await.is_err(),
            "{name} released a deleted version"
        );
        deployment
            .root(Method::POST, &row.data_path("undelete"), versions)
            .await;
        assert_released(&deployment, &client, row).await;

        let replacement = KeyPair::new_user().public_key();
        deployment
            .root(
                Method::POST,
                &row.data_path("data"),
                Some(json!({"data": {"value": replacement}})),
            )
            .await;
        values.push(replacement);
        assert!(
            matches!(deployment.pinned_release(&client, row).await, Err(ReleaseError::Denied)),
            "{name} released a pinned key after custody replaced it"
        );
        assert!(
            matches!(
                deployment
                    .release(
                        &client,
                        MODEL_VALIDATOR,
                        &row.key,
                        row.route.host,
                        row.route.header,
                        None
                    )
                    .await,
                Err(ReleaseError::Denied)
            ),
            "{name} released a value the history never activated"
        );
        for untouched in &enrolled[index + 1..] {
            assert_released(&deployment, &client, untouched).await;
        }
    }

    service.stop().await;
    let context = deployment.nats.jetstream().await;
    assert_no_fixture_value_in(&context, &values, 4 * enrolled.len()).await;
    for log in [first_log, second_log] {
        let log = std::fs::read_to_string(log).unwrap();
        assert!(log.contains("the secrets service is serving releases"), "{log}");
        for value in &values {
            assert!(!log.contains(value), "the service logged a key");
        }
    }
}
