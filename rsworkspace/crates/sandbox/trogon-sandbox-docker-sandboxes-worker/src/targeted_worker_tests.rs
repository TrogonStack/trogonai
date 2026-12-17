use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use async_nats::Client;
use futures::StreamExt;
use reqwest::Url;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::process::Command;
use trogon_nats::test_support::CoreTestServer;
use trogon_sandbox_contract::{
    CancelIntent, IsolationTier, LeaseAttemptIdentity, ProviderCleanupRequest, ProviderCleanupResponse,
    ProviderDispatchPayload, ProviderDispatchReply, ProviderKind, RunCommandResponse, WorkerDispatchProtocol,
    WorkerHeartbeat,
};
use trogon_sandbox_protocol::{
    AUTH_HEADER, AuthorityConfig, AuthorityMode, DispatchSigner, ENV_FENCE_FILE, ENV_PUBLIC_KEYS, ENV_PUBLIC_KEYS_FILE,
    ENV_VERIFY_MODE, OP_LEASE_DISPATCH, VerbScope, subjects,
};
use trogon_std::env::{ReadEnv, SystemEnv};
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use crate::api::CloudApi;
use crate::{DEFAULT_MAX_LEASES, DockerSandboxesProvider, DockerSandboxesWorker};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const KIND: ProviderKind = ProviderKind::DockerSandboxes;
const FIXTURE_NATS: &str = "DOCKER_SANDBOXES_WORKER_TEST_NATS";
const FIXTURE_API: &str = "DOCKER_SANDBOXES_WORKER_TEST_API";
const FIXTURE_STATE: &str = "DOCKER_SANDBOXES_WORKER_TEST_STATE";
const STOP: &str = "docker-sandboxes-worker-test.stop";
const ID: &str = "vm-test";
const RESOURCE: &str = "sandboxes/vm-test";
const SANDBOX_PATH: &str = "/v1/sandboxes/vm-test";
const CONTROL_TOKEN: &str = "Bearer mock-management";
const DATA_TOKEN: &str = "Bearer sandbox-scope";
const WAIT: Duration = Duration::from_secs(15);

fn cloud_sandbox(uri: &str, display_name: Value, labels: Value) -> Value {
    json!({
        "uid": ID,
        "name": RESOURCE,
        "displayName": display_name,
        "core": {
            "status": "running",
            "etag": "\"v1\"",
            "labels": labels,
            "endpoint": {
                "uri": uri,
                "protocol": "http",
                "credentialAudience": "fixture-data",
                "sandbox": RESOURCE,
                "sandboxUid": ID,
                "apiVersion": "v1",
                "capabilities": ["exec"],
                "authentication": { "scheme": "scopedBearer" },
            },
        },
    })
}

async fn mount_docker(mock: &MockServer) {
    let uri = mock.uri();
    let ownership = std::sync::Arc::new(std::sync::Mutex::new(None::<(Value, Value)>));
    let created = ownership.clone();
    let endpoint = uri.clone();
    Mock::given(method("POST"))
        .and(path("/v1/sandboxes"))
        .and(header("authorization", CONTROL_TOKEN))
        .respond_with(move |request: &Request| {
            let Ok(body) = serde_json::from_slice::<Value>(&request.body) else {
                return ResponseTemplate::new(400);
            };
            if body["startupExecution"] != json!({"rawImage": {"start": {"argv": ["sleep", "infinity"]}}}) {
                return ResponseTemplate::new(400);
            }
            let name = body["displayName"].clone();
            let labels = body["labels"].clone();
            let mut state = created.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *state = Some((name.clone(), labels.clone()));
            ResponseTemplate::new(201).set_body_json(cloud_sandbox(&endpoint, name, labels))
        })
        .expect(1)
        .mount(mock)
        .await;
    let live = ownership.clone();
    Mock::given(method("GET"))
        .and(path(SANDBOX_PATH))
        .and(header("authorization", CONTROL_TOKEN))
        .respond_with(move |_: &Request| {
            let state = live.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.as_ref().map_or(ResponseTemplate::new(404), |(name, labels)| {
                ResponseTemplate::new(200).set_body_json(cloud_sandbox(&uri, name.clone(), labels.clone()))
            })
        })
        .mount(mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/sandboxes/vm-test/endpoint-credentials"))
        .and(header("authorization", CONTROL_TOKEN))
        .and(body_json(json!({"permissions": ["sandboxesExec"]})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "token": "sandbox-scope",
            "audience": "fixture-data",
            "sandbox": RESOURCE,
            "permissions": ["sandboxesExec"],
        })))
        .expect(1)
        .mount(mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/processes/exec"))
        .and(header("authorization", DATA_TOKEN))
        .and(body_json(json!({"cmd": ["/bin/echo", "ok"], "workingDir": "/"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "exitCode": 0,
            "stdout": "b2sK",
        })))
        .expect(1)
        .mount(mock)
        .await;
    Mock::given(method("DELETE"))
        .and(path(SANDBOX_PATH))
        .and(header("authorization", CONTROL_TOKEN))
        .and(header("if-match", "\"v1\""))
        .respond_with(move |_: &Request| {
            ownership
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            ResponseTemplate::new(204)
        })
        .expect(1)
        .mount(mock)
        .await;
}

async fn request_signed<T: Serialize>(
    client: &Client,
    signer: &DispatchSigner,
    scope: &VerbScope,
    subject: String,
    request: &T,
) -> Result<async_nats::Message, Box<dyn std::error::Error>> {
    let body = serde_json::to_vec(request)?;
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(AUTH_HEADER, signer.sign_verb(&subject, &body, scope)?);
    Ok(tokio::time::timeout(WAIT, client.request_with_headers(subject, headers, body.into())).await??)
}

async fn run_worker_fixture(nats: &str) -> TestResult {
    let url = Url::parse(&SystemEnv.var(FIXTURE_API)?)?;
    let state = PathBuf::from(
        SystemEnv
            .var_os(FIXTURE_STATE)
            .ok_or("missing fixture state directory")?,
    );
    let client = async_nats::connect(nats).await?;
    let mut stop = client.subscribe(STOP).await?;
    let api = CloudApi::for_fixture(url.clone(), url)?;
    let provider = DockerSandboxesProvider::new(api, &state, None, DEFAULT_MAX_LEASES, Duration::from_secs(3))?;
    DockerSandboxesWorker::new(client, provider.into(), AuthorityConfig::new(AuthorityMode::Off))
        .run(async {
            let _ = stop.next().await;
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn targeted_worker_creates_runs_and_releases_a_docker_sandbox() -> TestResult {
    // The child gets its own process-wide dispatch verifier without changing the test runner's environment.
    if let Ok(nats) = SystemEnv.var(FIXTURE_NATS) {
        return run_worker_fixture(&nats).await;
    }
    let server = CoreTestServer::start().await;
    let nats = format!("nats://{}", server.address());
    let client = async_nats::connect(&nats).await?;
    let mut beats = client.subscribe(subjects::worker_heartbeat_filter(KIND)).await?;
    trogon_nats::test_support::confirm_subscribed(&client).await?;
    let mock = MockServer::start().await;
    mount_docker(&mock).await;
    let state = tempfile::tempdir()?;
    let signer = DispatchSigner::new("docker-sandboxes-worker-test", [42; 32]);
    let mut child = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "targeted_worker_tests::targeted_worker_creates_runs_and_releases_a_docker_sandbox",
            "--nocapture",
        ])
        .env(FIXTURE_NATS, &nats)
        .env(FIXTURE_API, mock.uri())
        .env(FIXTURE_STATE, state.path())
        .env(ENV_VERIFY_MODE, "require")
        .env(
            ENV_PUBLIC_KEYS,
            format!("{}:{}", signer.key_id(), signer.public_key_b64()),
        )
        .env_remove(ENV_PUBLIC_KEYS_FILE)
        .env(ENV_FENCE_FILE, state.path().join("fence"))
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let beat = tokio::time::timeout(WAIT, beats.next())
        .await?
        .ok_or("no worker heartbeat")?;
    let beat: WorkerHeartbeat = serde_json::from_slice(&beat.payload)?;
    assert_eq!(beat.dispatch_protocol, WorkerDispatchProtocol::TargetedV1);
    assert_eq!(beat.profile.isolation.supported_tiers, [IsolationTier::MicroVm]);

    let dispatch: ProviderDispatchPayload = serde_json::from_value(json!({
        "lease_id": "docker-test-lease",
        "request": {
            "tenant": "test",
            "provider_pref": ["docker_sandboxes"],
            "spec": {
                "image": {"kind": "registry", "reference": {
                    "registry": "docker.io", "repository": "library/alpine", "tag": "3.22"
                }},
                "workspace": {"empty": {}},
                "cpu_seconds": 10,
                "memory_mib": 512,
                "env": {},
                "boot_mode": "bare",
            },
            "ttl_seconds": 60,
            "idempotency_key": "test",
            "tags": {"client": "sandbox-ws-client"},
        },
        "target": {"worker_id": beat.worker_id, "attempt_id": "docker-test-attempt", "epoch": 1},
    }))?;
    let target = dispatch.target.clone().ok_or("no dispatch target")?;
    let subject = subjects::worker_dispatch(KIND, &target.worker_id);
    let signed = signer.sign_payload(&serde_json::to_vec(&dispatch)?, OP_LEASE_DISPATCH)?;
    for _ in 0..2 {
        let reply = tokio::time::timeout(WAIT, client.request(subject.clone(), signed.clone().into())).await??;
        let response: ProviderDispatchReply = serde_json::from_slice(&reply.payload)?;
        let ProviderDispatchReply::Granted(grant) = response else {
            return Err(format!("dispatch did not grant the Docker sandbox: {response:?}").into());
        };
        assert_eq!(grant.sandbox_id.as_str(), ID);
    }

    let scope = VerbScope {
        tenant: dispatch.request.tenant,
        lease_id: dispatch.lease_id.clone(),
        worker_id: Some(target.worker_id.clone()),
        attempt_id: Some(target.attempt_id.clone()),
        epoch: target.epoch,
    };
    let command_subject = subjects::provider_run_command(KIND, &dispatch.lease_id);
    let command = json!({"lease_id": dispatch.lease_id, "command": ["/bin/echo", "ok"], "timeout_seconds": 5});
    let wrong_worker = VerbScope {
        worker_id: Some(trogon_sandbox_contract::WorkerId::new("another-worker")?),
        ..scope.clone()
    };
    let no_reply = tokio::time::timeout(
        Duration::from_millis(300),
        request_signed(&client, &signer, &wrong_worker, command_subject.clone(), &command),
    )
    .await;
    assert!(no_reply.is_err(), "a broadcast answered on behalf of another worker");

    let run = request_signed(&client, &signer, &scope, command_subject, &command).await?;
    let response: RunCommandResponse = serde_json::from_slice(&run.payload)?;
    let RunCommandResponse::Completed(output) = response else {
        return Err(format!("Docker sandbox command did not complete: {response:?}").into());
    };
    assert_eq!(output.exit_code, 0);
    assert_eq!(output.stdout, b"ok\n");

    let worker_id = target.worker_id.clone();
    let cleanup = ProviderCleanupRequest {
        identity: LeaseAttemptIdentity {
            lease_id: dispatch.lease_id,
            provider: KIND,
            target,
        },
        intent: CancelIntent::Release,
    };
    let reply = request_signed(
        &client,
        &signer,
        &scope,
        subjects::worker_cleanup(KIND, &worker_id),
        &cleanup,
    )
    .await?;
    assert_eq!(
        serde_json::from_slice::<ProviderCleanupResponse>(&reply.payload)?,
        ProviderCleanupResponse::Cleaned {
            identity: cleanup.identity,
            intent: cleanup.intent
        },
    );
    client.publish(STOP, bytes::Bytes::new()).await?;
    client.flush().await?;
    assert!(tokio::time::timeout(WAIT, child.wait()).await??.success());
    mock.verify().await;
    Ok(())
}
