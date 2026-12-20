use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::header::AUTHORIZATION;
use reqwest::{StatusCode, Url};
use serde_json::{Value, json};
use wiremock::matchers::{body_bytes, body_json, body_partial_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::constants::OWNER_LABEL;
use super::{ApiError, CloudApi, CreateRequest, EndpointTrust, ExecRequest, SandboxId, SandboxIdentity, SandboxStatus};

const MANAGEMENT_TOKEN: &str = "mock-management";
const ENDPOINT_TOKEN: &str = "mock-sandbox-endpoint";
const ID: &str = "provider-id-123";
const RESOURCE: &str = "sandboxes/provider-id-123";
const AUDIENCE: &str = "mock-sandbox-audience";
const RESOURCE_PATH: &str = "/management/v1/sandboxes/provider-id-123";
const CREDENTIAL_PATH: &str = "/management/v1/sandboxes/provider-id-123/endpoint-credentials";

fn url(value: &str) -> Result<Url> {
    Ok(Url::parse(value)?)
}

fn mock_api(control: &MockServer, data: &MockServer) -> Result<CloudApi> {
    Ok(CloudApi::for_fixture(
        url(&format!("{}/management", control.uri()))?,
        url(&data.uri())?,
    )?)
}

fn sandbox(identity: &SandboxIdentity, status: &str) -> Value {
    json!({
        "uid": ID,
        "name": RESOURCE,
        "displayName": identity.display_name,
        "core": {
            "status": status,
            "etag": "\"v1\"",
            "labels": { (OWNER_LABEL): identity.fingerprint },
        },
    })
}

fn with_endpoint(mut sandbox: Value, endpoint_uri: &str) -> Value {
    sandbox["core"]["endpoint"] = json!({
        "uri": endpoint_uri,
        "protocol": "http",
        "credentialAudience": AUDIENCE,
        "sandbox": RESOURCE,
        "sandboxUid": ID,
        "apiVersion": "v1",
        "capabilities": ["exec", "readFile", "writeFile"],
        "authentication": { "scheme": "scopedBearer" },
    });
    sandbox
}

async fn mount_read(control: &MockServer, sandbox: Value) {
    Mock::given(method("GET"))
        .and(path(RESOURCE_PATH))
        .and(header(AUTHORIZATION.as_str(), "Bearer mock-management"))
        .respond_with(ResponseTemplate::new(200).set_body_json(sandbox))
        .mount(control)
        .await;
}

async fn mount_credential(control: &MockServer, permission: &str, audience: &str) {
    Mock::given(method("POST"))
        .and(path(CREDENTIAL_PATH))
        .and(header(AUTHORIZATION.as_str(), "Bearer mock-management"))
        .and(body_json(json!({ "permissions": [permission] })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "token": ENDPOINT_TOKEN,
            "audience": audience,
            "sandbox": RESOURCE,
            "permissions": [permission],
        })))
        .expect(1)
        .mount(control)
        .await;
}

fn create_request() -> CreateRequest {
    CreateRequest {
        image_ref: "docker.io/library/alpine:3.22".into(),
        boot_mode: trogon_sandbox_contract::BootMode::EntrypointDefault,
        environment: BTreeMap::new(),
        ttl_seconds: Some(3600),
        cpus: 1,
        memory_mib: 2048,
        guest_architecture: None,
    }
}

fn exec_request() -> ExecRequest {
    ExecRequest {
        cmd: vec!["/bin/sh".into(), "-c".into(), "printf hello".into()],
        env: BTreeMap::new(),
        working_dir: Some("/workspace".into()),
        user: None,
    }
}

#[tokio::test]
async fn create_has_owned_display_name_native_expiry_and_stable_replay_key() -> Result<()> {
    let control = MockServer::start().await;
    let api = mock_api(&control, &control)?;
    let identity = SandboxIdentity::new("test-tenant", "test-lease", "first-attempt");
    Mock::given(method("POST"))
        .and(path("/management/v1/sandboxes"))
        .and(header(AUTHORIZATION.as_str(), "Bearer mock-management"))
        .and(header("idempotency-key", identity.fingerprint.as_str()))
        .and(body_json(json!({
            "displayName": identity.display_name,
            "imageRef": "docker.io/library/alpine:3.22",
            "labels": { (OWNER_LABEL): identity.fingerprint },
            "resources": { "cpus": 1, "memoryMib": 2048 },
            "features": { "timeouts": { "timeout": "3600s", "onTimeout": "delete" } },
        })))
        .respond_with(ResponseTemplate::new(202).set_body_json(sandbox(&identity, "creating")))
        .expect(2)
        .mount(&control)
        .await;

    for _ in 0..2 {
        let granted = api.create(&identity, &create_request()).await?;
        assert_eq!(granted.id.as_str(), ID);
        assert_eq!(granted.status, SandboxStatus::Creating);
    }
    Ok(())
}

#[tokio::test]
async fn create_names_the_platform_when_an_architecture_is_chosen() -> Result<()> {
    let control = MockServer::start().await;
    let api = mock_api(&control, &control)?;
    let identity = SandboxIdentity::new("test-tenant", "test-lease", "first-attempt");
    Mock::given(method("POST"))
        .and(path("/management/v1/sandboxes"))
        .and(body_partial_json(
            json!({ "platform": { "os": "linux", "architecture": "arm64" } }),
        ))
        .respond_with(ResponseTemplate::new(202).set_body_json(sandbox(&identity, "creating")))
        .expect(1)
        .mount(&control)
        .await;

    let mut request = create_request();
    request.guest_architecture = Some(trogon_sandbox_contract::GuestArchitecture::Arm64);
    api.create(&identity, &request).await?;
    Ok(())
}

#[tokio::test]
async fn cleanup_discovery_uses_label_and_all_pages() -> Result<()> {
    let control = MockServer::start().await;
    let api = mock_api(&control, &control)?;
    let identity = SandboxIdentity::new("test-tenant", "test-lease", "first-attempt");
    let mut unrelated = sandbox(&identity, "running");
    unrelated["core"]["labels"][OWNER_LABEL] = json!("unrelated-owner");
    Mock::given(method("GET"))
        .and(path("/management/v1/sandboxes"))
        .and(query_param("pageToken", "next-page"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "sandboxes": [sandbox(&identity, "running")],
        })))
        .expect(1)
        .mount(&control)
        .await;
    Mock::given(method("GET"))
        .and(path("/management/v1/sandboxes"))
        .and(query_param("filter", format!("display_name={}", identity.display_name)))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "sandboxes": [unrelated],
            "nextPageToken": "next-page",
        })))
        .expect(1)
        .mount(&control)
        .await;
    mount_read(&control, sandbox(&identity, "running")).await;

    assert_eq!(
        api.find(&identity).await?.context("owned sandbox missing")?.id.as_str(),
        ID
    );
    Ok(())
}

#[tokio::test]
async fn deletion_sends_observed_etag_and_keeps_async_removal_pending() -> Result<()> {
    let control = MockServer::start().await;
    let api = mock_api(&control, &control)?;
    mount_read(
        &control,
        sandbox(
            &SandboxIdentity::new("test-tenant", "test-lease", "first-attempt"),
            "running",
        ),
    )
    .await;
    Mock::given(method("DELETE"))
        .and(path(RESOURCE_PATH))
        .and(header("if-match", "\"v1\""))
        .and(query_param("force", "true"))
        .respond_with(ResponseTemplate::new(202))
        .expect(1)
        .mount(&control)
        .await;

    assert!(!api.delete(&SandboxId::new(ID)?).await?);
    Ok(())
}

#[tokio::test]
async fn exec_uses_scoped_credential_and_preserves_binary_output() -> Result<()> {
    let control = MockServer::start().await;
    let data = MockServer::start().await;
    let api = mock_api(&control, &data)?;
    let identity = SandboxIdentity::new("test-tenant", "test-lease", "first-attempt");
    mount_read(
        &control,
        with_endpoint(sandbox(&identity, "running"), &format!("{}/sandbox", data.uri())),
    )
    .await;
    mount_credential(&control, "sandboxesExec", AUDIENCE).await;
    Mock::given(method("POST"))
        .and(path("/sandbox/v1/processes/exec"))
        .and(header(AUTHORIZATION.as_str(), "Bearer mock-sandbox-endpoint"))
        .and(body_json(
            json!({"cmd": ["/bin/sh", "-c", "printf hello"], "workingDir": "/workspace"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "exitCode": 5,
            "stdout": "AP8=",
            "stderr": "aGVsbG8=",
            "incomplete": true,
        })))
        .expect(1)
        .mount(&data)
        .await;

    let output = api
        .exec(&SandboxId::new(ID)?, &exec_request(), Duration::from_secs(3))
        .await?;
    assert_eq!(output.exit_code, 5);
    assert_eq!(output.stdout, [0, 255]);
    assert_eq!(output.stderr, b"hello");
    assert!(output.incomplete);
    Ok(())
}

#[tokio::test]
async fn exec_rejects_endpoint_scope_before_asking_for_credentials() -> Result<()> {
    let control = MockServer::start().await;
    let data = MockServer::start().await;
    let api = mock_api(&control, &data)?;
    let identity = SandboxIdentity::new("test-tenant", "test-lease", "first-attempt");
    mount_read(&control, with_endpoint(sandbox(&identity, "running"), &control.uri())).await;
    Mock::given(method("POST"))
        .and(path(CREDENTIAL_PATH))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&control)
        .await;

    assert!(matches!(
        api.exec(&SandboxId::new(ID)?, &exec_request(), Duration::from_secs(3))
            .await,
        Err(ApiError::UnsafeEndpoint)
    ));
    Ok(())
}

#[tokio::test]
async fn exec_rejects_wrong_audience_without_sending_credentials_to_data_plane() -> Result<()> {
    let control = MockServer::start().await;
    let data = MockServer::start().await;
    let api = mock_api(&control, &data)?;
    let identity = SandboxIdentity::new("test-tenant", "test-lease", "first-attempt");
    mount_read(&control, with_endpoint(sandbox(&identity, "running"), &data.uri())).await;
    mount_credential(&control, "sandboxesExec", "wrong-audience").await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&data)
        .await;

    assert!(matches!(
        api.exec(&SandboxId::new(ID)?, &exec_request(), Duration::from_secs(3))
            .await,
        Err(ApiError::CredentialBinding)
    ));
    Ok(())
}

#[tokio::test]
async fn files_use_raw_bytes_and_separate_scope() -> Result<()> {
    let control = MockServer::start().await;
    let data = MockServer::start().await;
    let api = mock_api(&control, &data)?;
    let identity = SandboxIdentity::new("test-tenant", "test-lease", "first-attempt");
    mount_read(&control, with_endpoint(sandbox(&identity, "running"), &data.uri())).await;
    mount_credential(&control, "sandboxesFilesRead", AUDIENCE).await;
    mount_credential(&control, "sandboxesFilesWrite", AUDIENCE).await;
    let file = bytes::Bytes::from_static(b"\0\xff\n");
    Mock::given(method("PUT"))
        .and(path("/v1/files/content"))
        .and(query_param("path", "/workspace/greeting#1"))
        .and(query_param("mode", "384"))
        .and(header("content-type", "application/octet-stream"))
        .and(header(AUTHORIZATION.as_str(), "Bearer mock-sandbox-endpoint"))
        .and(body_bytes(file.clone()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(1)
        .mount(&data)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/files/content"))
        .and(query_param("path", "/workspace/greeting#1"))
        .and(header(AUTHORIZATION.as_str(), "Bearer mock-sandbox-endpoint"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(file.as_ref(), "application/octet-stream"))
        .expect(1)
        .mount(&data)
        .await;
    let id = SandboxId::new(ID)?;
    api.write_file(&id, "/workspace/greeting#1", Some(0o600), file.clone())
        .await?;
    assert_eq!(api.read_file(&id, "/workspace/greeting#1", 3).await?, file);
    Ok(())
}

#[test]
fn endpoint_subdomains_are_explicit_and_match_whole_dns_labels() -> Result<()> {
    let exact = EndpointTrust::Exact(url("https://endpoints.docker.com")?);
    let subdomains = EndpointTrust::Subdomains(url("https://endpoints.docker.com")?);
    assert!(!exact.permits(&url("https://guest.endpoints.docker.com")?));
    assert!(subdomains.permits(&url("https://guest.endpoints.docker.com")?));
    assert!(subdomains.permits(&url("https://endpoints.docker.com")?));
    assert!(!subdomains.permits(&url("https://badendpoints.docker.com")?));
    assert!(!subdomains.permits(&url("https://endpoints.docker.com.attacker.invalid")?));
    assert!(!subdomains.permits(&url("http://endpoints.docker.com")?));
    assert!(!subdomains.permits(&url("https://endpoints.docker.com:444")?));
    assert!(matches!(
        CloudApi::with_docker_pat_endpoint_subdomains("fixture-user", MANAGEMENT_TOKEN, url("https://127.0.0.1")?),
        Err(ApiError::InvalidOrigin)
    ));
    Ok(())
}

#[test]
fn ambiguous_create_outcomes_do_not_mistake_prior_admission_for_refusal() {
    assert!(ApiError::Timeout.create_may_have_succeeded());
    assert!(ApiError::IdentityMismatch.create_may_have_succeeded());
    assert!(ApiError::Http(StatusCode::CONFLICT).create_may_have_succeeded());
    assert!(!ApiError::Http(StatusCode::BAD_REQUEST).create_may_have_succeeded());
}

#[test]
fn identity_hash_distinguishes_fields_and_incarnations() {
    assert_ne!(
        SandboxIdentity::new("ab", "c", "a").fingerprint,
        SandboxIdentity::new("a", "bc", "a").fingerprint
    );
    assert_ne!(
        SandboxIdentity::new("a", "b", "a").fingerprint,
        SandboxIdentity::new("a", "b", "b").fingerprint
    );
    assert_eq!(SandboxIdentity::new("a", "b", "a").display_name.len(), 64);
    assert!(SandboxId::new("..").is_err());
    assert!(SandboxId::new("invalid/id").is_err());
}

fn fixture_access_token(marker: &str, offset_seconds: i64) -> Result<String> {
    let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())?;
    let claims = json!({"exp": now + offset_seconds});
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string());
    Ok(format!("fixture.{payload}.{marker}"))
}

fn pat_api(control: &MockServer) -> Result<CloudApi> {
    let mut api = mock_api(control, control)?;
    api.management_authentication = super::auth::ManagementAuthentication::pat_fixture(
        url(&format!("{}/v2/auth/token", control.uri()))?,
        "fixture-user",
        MANAGEMENT_TOKEN,
    )?;
    Ok(api)
}

#[tokio::test]
async fn stale_access_token_is_rotated_without_replaying_the_mutation() -> Result<()> {
    let control = MockServer::start().await;
    let api = pat_api(&control)?;
    let first = fixture_access_token("first", 600)?;
    let second = fixture_access_token("second", 600)?;
    let tokens = [first.clone(), second.clone()];
    let calls = AtomicUsize::new(0);

    Mock::given(method("POST"))
        .and(path("/v2/auth/token"))
        .and(body_json(
            json!({"identifier": "fixture-user", "secret": MANAGEMENT_TOKEN}),
        ))
        .respond_with(move |_: &wiremock::Request| {
            let step = calls.fetch_add(1, Ordering::Relaxed);
            tokens.get(step).map_or_else(
                || ResponseTemplate::new(500),
                |token| ResponseTemplate::new(200).set_body_json(json!({"access_token": token})),
            )
        })
        .expect(2)
        .mount(&control)
        .await;
    Mock::given(method("POST"))
        .and(path("/management/v1/sandboxes"))
        .and(header(AUTHORIZATION.as_str(), format!("Bearer {first}").as_str()))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&control)
        .await;
    Mock::given(method("GET"))
        .and(path(RESOURCE_PATH))
        .and(header(AUTHORIZATION.as_str(), format!("Bearer {second}").as_str()))
        .respond_with(ResponseTemplate::new(404))
        .expect(2)
        .mount(&control)
        .await;

    let identity = SandboxIdentity::new("test-tenant", "test-lease", "first-attempt");
    assert!(matches!(
        api.create(&identity, &create_request()).await,
        Err(ApiError::Http(StatusCode::UNAUTHORIZED))
    ));
    let id = SandboxId::new(ID)?;
    assert!(api.get(&id).await?.is_none());
    assert!(api.get(&id).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn expired_access_token_fails_before_cloud_request() -> Result<()> {
    let control = MockServer::start().await;
    let api = pat_api(&control)?;
    let expired = fixture_access_token("expired", -1)?;
    Mock::given(method("POST"))
        .and(path("/v2/auth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": expired
        })))
        .expect(1)
        .mount(&control)
        .await;
    Mock::given(method("GET"))
        .and(path(RESOURCE_PATH))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&control)
        .await;
    assert!(matches!(
        api.get(&SandboxId::new(ID)?).await,
        Err(ApiError::TokenExchangeResponse)
    ));
    Ok(())
}

#[tokio::test]
async fn data_redirect_is_rejected_without_a_second_request() -> Result<()> {
    let control = MockServer::start().await;
    let data = MockServer::start().await;
    let unintended = MockServer::start().await;
    let api = mock_api(&control, &data)?;
    let identity = SandboxIdentity::new("test-tenant", "test-lease", "first-attempt");
    mount_read(&control, with_endpoint(sandbox(&identity, "running"), &data.uri())).await;
    mount_credential(&control, "sandboxesExec", AUDIENCE).await;
    Mock::given(method("POST"))
        .and(path("/v1/processes/exec"))
        .respond_with(ResponseTemplate::new(307).insert_header("location", unintended.uri()))
        .expect(1)
        .mount(&data)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&unintended)
        .await;

    assert!(matches!(
        api.exec(&SandboxId::new(ID)?, &exec_request(), Duration::from_secs(3))
            .await,
        Err(ApiError::Http(StatusCode::TEMPORARY_REDIRECT))
    ));
    Ok(())
}

#[test]
fn management_route_and_owner_fence_survive_pat_rotation() -> Result<()> {
    let endpoint = url("https://endpoints.docker.com")?;
    let first = CloudApi::with_docker_pat("fixture-user", "first-fixture-pat", endpoint.clone())?;
    let rotated = CloudApi::with_docker_pat("fixture-user", "second-fixture-pat", endpoint.clone())?;
    let different = CloudApi::with_docker_pat("different-fixture-user", "third-fixture-pat", endpoint)?;
    assert_eq!(first.base.as_str(), "https://connect.docker.com/sandboxes");
    assert_eq!(first.owner_fingerprint(), rotated.owner_fingerprint());
    assert_ne!(first.owner_fingerprint(), different.owner_fingerprint());
    Ok(())
}

#[test]
fn running_status_without_an_exec_endpoint_is_pending() -> Result<()> {
    let api = CloudApi::with_docker_pat("fixture-user", MANAGEMENT_TOKEN, url("https://endpoints.docker.com")?)?;
    let identity = SandboxIdentity::new("test-tenant", "test-lease", "first-attempt");
    let wire: super::model::SandboxWire = serde_json::from_value(sandbox(&identity, "running"))?;
    assert!(matches!(
        api.validate_exec_endpoint(&wire.parse()?),
        Err(ApiError::NotReady)
    ));
    Ok(())
}

#[tokio::test]
async fn api_distinguishes_exec_preflight_failure_from_uncertain_submission() -> Result<()> {
    let control = MockServer::start().await;
    let data = MockServer::start().await;
    let api = mock_api(&control, &data)?;
    Mock::given(method("GET"))
        .and(path(RESOURCE_PATH))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&control)
        .await;
    let id = SandboxId::new(ID)?;
    assert!(matches!(
        api.exec(&id, &exec_request(), Duration::from_secs(3)).await,
        Err(ApiError::Http(StatusCode::INTERNAL_SERVER_ERROR))
    ));

    control.reset().await;
    let identity = SandboxIdentity::new("test-tenant", "test-lease", "first-attempt");
    mount_read(&control, with_endpoint(sandbox(&identity, "running"), &data.uri())).await;
    mount_credential(&control, "sandboxesExec", AUDIENCE).await;
    Mock::given(method("POST"))
        .and(path("/v1/processes/exec"))
        .respond_with(ResponseTemplate::new(502))
        .expect(1)
        .mount(&data)
        .await;
    assert!(matches!(
        api.exec(&id, &exec_request(), Duration::from_secs(3)).await,
        Err(ApiError::ExecUncertain)
    ));
    Ok(())
}

#[tokio::test]
async fn read_file_distinguishes_missing_sandbox_and_missing_guest_file() -> Result<()> {
    let control = MockServer::start().await;
    let data = MockServer::start().await;
    let api = mock_api(&control, &data)?;
    let id = SandboxId::new(ID)?;
    assert!(matches!(
        api.read_file(&id, "/workspace/missing", 3).await,
        Err(ApiError::NotFound)
    ));

    let identity = SandboxIdentity::new("test-tenant", "test-lease", "first-attempt");
    mount_read(&control, with_endpoint(sandbox(&identity, "running"), &data.uri())).await;
    mount_credential(&control, "sandboxesFilesRead", AUDIENCE).await;
    Mock::given(method("GET"))
        .and(path("/v1/files/content"))
        .and(query_param("path", "/workspace/missing"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&data)
        .await;
    assert!(matches!(
        api.read_file(&id, "/workspace/missing", 3).await,
        Err(ApiError::GuestFileNotFound)
    ));
    Ok(())
}
