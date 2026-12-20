use std::sync::Mutex;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use reqwest::{StatusCode, Url};
use serde_json::{Value, json};
use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, GuestArchitecture, GuestRuntime, LeaseAttemptIdentity, LeaseId, LeaseRequest,
    ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind, RunCommandRequest,
    TenantId, WorkerId,
};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use crate::api::{ApiError, CloudApi};
use crate::spec::prepare_create;
use crate::{DockerSandboxesProvider, ProviderError, capability_profile};

const SANDBOX_ID: &str = "sandbox-fixture";
const RESOURCE: &str = "sandboxes/sandbox-fixture";

#[derive(Default)]
struct Inventory {
    resource: Option<Value>,
    creates: usize,
    deletes: usize,
    lose_create_response: bool,
    hide_from_list: bool,
    lose_delete_response: bool,
}

#[derive(Clone)]
struct FakeDocker {
    inventory: Arc<Mutex<Inventory>>,
    url: String,
}

impl Respond for FakeDocker {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut inventory = self.inventory.lock().unwrap_or_else(PoisonError::into_inner);
        match (request.method.as_str(), request.url.path()) {
            ("POST", "/management/v1/sandboxes") => {
                inventory.creates += 1;
                let Ok(body) = request.body_json::<Value>() else {
                    return ResponseTemplate::new(400);
                };
                let resource = json!({
                    "uid": SANDBOX_ID,
                    "name": RESOURCE,
                    "displayName": body["displayName"],
                    "core": {
                        "status": "running",
                        "etag": "\"v1\"",
                        "labels": body["labels"],
                        "endpoint": {
                            "uri": format!("{}/sandbox", self.url),
                            "protocol": "http",
                            "credentialAudience": "fixture",
                            "sandbox": RESOURCE,
                            "sandboxUid": SANDBOX_ID,
                            "apiVersion": "v1",
                            "capabilities": ["exec"],
                            "authentication": { "scheme": "scopedBearer" },
                        },
                    },
                });
                inventory.resource = Some(resource.clone());
                if inventory.lose_create_response {
                    ResponseTemplate::new(502)
                } else {
                    ResponseTemplate::new(201).set_body_json(resource)
                }
            }
            ("GET", "/management/v1/sandboxes") => ResponseTemplate::new(200).set_body_json(json!({
                "sandboxes": inventory.resource.iter().filter(|_| !inventory.hide_from_list).collect::<Vec<_>>()
            })),
            ("GET", "/management/v1/sandboxes/sandbox-fixture") => match &inventory.resource {
                Some(resource) => ResponseTemplate::new(200).set_body_json(resource),
                None => ResponseTemplate::new(404),
            },
            ("POST", "/management/v1/sandboxes/sandbox-fixture/endpoint-credentials") => ResponseTemplate::new(200)
                .set_body_json(json!({
                    "token": "fixture-endpoint",
                    "audience": "fixture",
                    "sandbox": RESOURCE,
                    "permissions": ["sandboxesExec"],
                })),
            ("POST", "/sandbox/v1/processes/exec") => ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(2))
                .set_body_json(json!({"exitCode": 0, "stdout": "", "stderr": "", "incomplete": false})),
            ("DELETE", "/management/v1/sandboxes/sandbox-fixture") => {
                inventory.deletes += 1;
                inventory.resource = None;
                if inventory.lose_delete_response {
                    ResponseTemplate::new(502)
                } else {
                    ResponseTemplate::new(204)
                }
            }
            _ => ResponseTemplate::new(404),
        }
    }
}

impl FakeDocker {
    async fn start(lose_create_response: bool) -> (MockServer, Self) {
        let server = MockServer::start().await;
        let fake = Self {
            inventory: Arc::new(Mutex::new(Inventory {
                lose_create_response,
                ..Inventory::default()
            })),
            url: server.uri(),
        };
        Mock::given(any()).respond_with(fake.clone()).mount(&server).await;
        (server, fake)
    }

    fn api(&self) -> anyhow::Result<CloudApi> {
        Ok(CloudApi::for_fixture(
            Url::parse(&format!("{}/management", self.url))?,
            Url::parse(&self.url)?,
        )?)
    }

    fn counts(&self) -> (usize, usize) {
        let inventory = self.inventory.lock().unwrap_or_else(PoisonError::into_inner);
        (inventory.creates, inventory.deletes)
    }

    fn provider(&self, state_dir: &std::path::Path) -> anyhow::Result<DockerSandboxesProvider> {
        Ok(DockerSandboxesProvider::new(
            self.api()?,
            state_dir,
            Some(WorkerId::new("fixture-worker")?),
            1,
            Duration::from_secs(2),
        )?)
    }
}

fn request() -> Value {
    json!({
        "tenant": "fixture",
        "provider_pref": ["docker_sandboxes"],
        "spec": {
            "image": {
                "kind": "registry",
                "reference": {"registry": "docker.io", "repository": "library/alpine", "tag": "3.22"},
            },
            "workspace": {"empty": {}},
            "cpu_seconds": 10,
            "memory_mib": 2049,
            "env": {},
        },
        "ttl_seconds": 60,
        "idempotency_key": "fixture",
        "isolation_tier": "micro_vm",
    })
}

fn payload() -> anyhow::Result<ProviderDispatchPayload> {
    Ok(serde_json::from_value(json!({
        "lease_id": "fixture-lease",
        "request": request(),
        "target": {"worker_id": "fixture-worker", "attempt_id": "fixture-attempt", "epoch": 1},
    }))?)
}

fn identity(dispatch: &ProviderDispatchPayload) -> anyhow::Result<LeaseAttemptIdentity> {
    Ok(LeaseAttemptIdentity {
        lease_id: dispatch.lease_id.clone(),
        provider: ProviderKind::DockerSandboxes,
        target: dispatch
            .target
            .clone()
            .ok_or_else(|| anyhow::anyhow!("missing target"))?,
    })
}

#[test]
fn compute_and_restrictions_are_decided_before_admission() -> anyhow::Result<()> {
    let validated: LeaseRequest = serde_json::from_value(request())?;
    let create = prepare_create(&validated, &capability_profile(1))?;
    assert_eq!((create.cpus, create.memory_mib), (2, 4096));
    assert_eq!(create.ttl_seconds, Some(60));

    let mut denied = request();
    denied["spec"]["network_policy"] = json!("deny_all");
    let denied: LeaseRequest = serde_json::from_value(denied)?;
    assert!(matches!(
        prepare_create(&denied, &capability_profile(1)),
        Err(ProviderError::Unsupported(_))
    ));

    let mut denied = request();
    denied["required_capabilities"] = json!({"needs_cpu_time_limit": true});
    let denied: LeaseRequest = serde_json::from_value(denied)?;
    assert!(matches!(
        prepare_create(&denied, &capability_profile(1)),
        Err(ProviderError::CpuBudgetUnsupported { cpu_seconds: 10 })
    ));
    Ok(())
}

#[tokio::test]
async fn the_configured_architecture_is_advertised_and_created() -> anyhow::Result<()> {
    let (server, fake) = FakeDocker::start(false).await;
    let dir = tempfile::tempdir()?;
    let provider = fake.provider(dir.path())?;
    assert_eq!(provider.profile().placement.guest, None);
    let provider = provider.with_guest_architecture(Some(GuestArchitecture::Arm64));
    assert_eq!(
        provider.profile().placement.guest,
        Some(GuestRuntime::native_linux(GuestArchitecture::Arm64))
    );

    provider.lease_dispatch(&payload()?).await?;
    let requests = server.received_requests().await.unwrap_or_default();
    let create = requests
        .iter()
        .find(|request| request.method.as_str() == "POST" && request.url.path() == "/management/v1/sandboxes")
        .ok_or_else(|| anyhow::anyhow!("no create request"))?;
    assert_eq!(
        create.body_json::<Value>()?["platform"],
        json!({"os": "linux", "architecture": "arm64"})
    );
    Ok(())
}

#[tokio::test]
async fn dispatch_replays_a_grant_and_cleanup_respects_tenant_and_attempt() -> anyhow::Result<()> {
    let (_server, fake) = FakeDocker::start(false).await;
    let dir = tempfile::tempdir()?;
    let provider = fake.provider(dir.path())?;
    let dispatch = payload()?;
    let receipt = provider.lease_dispatch(&dispatch).await?;
    let retry = provider.lease_dispatch(&dispatch).await?;
    assert_eq!(receipt, retry);
    assert_eq!(receipt.sandbox_id.as_str(), SANDBOX_ID);
    assert_eq!(fake.counts(), (1, 0));

    let request = ProviderCleanupRequest {
        identity: identity(&dispatch)?,
        intent: CancelIntent::Purge,
    };
    let wrong_tenant = TenantId::new("other")?;
    assert!(matches!(
        provider.cleanup(&request, Some(&wrong_tenant)).await,
        ProviderCleanupResponse::Failed { .. }
    ));
    assert_eq!(fake.counts(), (1, 0));

    let mut stale = request.clone();
    stale.identity.target.attempt_id = DispatchAttemptId::new("other-attempt")?;
    let stale_reply = provider.cleanup(&stale, Some(&dispatch.request.tenant)).await;
    assert!(matches!(stale_reply, ProviderCleanupResponse::Failed { .. }));
    assert!(provider.owns(&dispatch.lease_id).await);
    assert_eq!(fake.counts(), (1, 0));

    let reply = provider.cleanup(&request, Some(&dispatch.request.tenant)).await;
    assert!(matches!(reply, ProviderCleanupResponse::Cleaned { .. }));
    assert!(!provider.owns(&dispatch.lease_id).await);
    assert_eq!(fake.counts(), (1, 1));
    Ok(())
}

#[tokio::test]
async fn restart_releases_an_attempt_interrupted_before_create_submission() -> anyhow::Result<()> {
    let (server, fake) = FakeDocker::start(false).await;
    let dir = tempfile::tempdir()?;
    let dispatch = payload()?;
    let identity = identity(&dispatch)?;
    {
        let provider = fake.provider(dir.path())?;
        let allocations = provider.allocations.lock().await;
        let mut pending = Box::pin(provider.lease_dispatch(&dispatch));
        assert!(futures::poll!(pending.as_mut()).is_pending());
        assert!(provider.ledger.authority_state(&identity).await?.is_some());
        drop(pending);
        drop(allocations);
    }

    let restarted = fake.provider(dir.path())?;
    restarted.recover().await?;
    assert_eq!(restarted.current_leases().await, 0);
    assert!(
        server
            .received_requests()
            .await
            .is_some_and(|requests| requests.is_empty())
    );
    Ok(())
}

#[tokio::test]
async fn restart_recovers_a_remote_create_that_had_no_receipt() -> anyhow::Result<()> {
    let (_server, fake) = FakeDocker::start(true).await;
    let dir = tempfile::tempdir()?;
    let dispatch = payload()?;
    let identity = identity(&dispatch)?;
    let tenant = &dispatch.request.tenant;
    {
        let provider = fake.provider(dir.path())?;
        let owner = super::sandbox_identity(&identity, tenant)?;
        let create = prepare_create(&dispatch.request, &provider.profile())?;
        let result = provider
            .ledger
            .dispatch::<_, _, ProviderError>(&identity, tenant, || async {
                provider.api.create(&owner, &create).await?;
                Err(ProviderError::AmbiguousCreate)
            })
            .await;
        assert!(matches!(
            result,
            Err(ProviderError::Api(ApiError::Http(StatusCode::BAD_GATEWAY)))
        ));
        assert_eq!(fake.counts(), (1, 0));
    }

    let restarted = fake.provider(dir.path())?;
    restarted.recover().await?;
    assert_eq!(fake.counts(), (1, 1));
    let state = restarted
        .ledger
        .authority_state(&identity)
        .await?
        .ok_or_else(|| anyhow::anyhow!("no recovered attempt"))?;
    assert!(state.backend_cleaned);
    assert!(!restarted.owns(&dispatch.lease_id).await);
    Ok(())
}

#[tokio::test]
async fn retries_only_startup_attempts_and_keeps_an_id_after_a_lost_delete_response() -> anyhow::Result<()> {
    let (_server, fake) = FakeDocker::start(true).await;
    let dir = tempfile::tempdir()?;
    let dispatch = payload()?;
    let identity = identity(&dispatch)?;
    let tenant = &dispatch.request.tenant;
    {
        let provider = fake.provider(dir.path())?;
        let owner = super::sandbox_identity(&identity, tenant)?;
        let create = prepare_create(&dispatch.request, &provider.profile())?;
        let result = provider
            .ledger
            .dispatch_with_deferred_start::<_, _, ProviderError>(&identity, tenant, || async {
                provider.ledger.start_allocation(&identity).await?;
                provider.api.create(&owner, &create).await?;
                Err(ProviderError::AmbiguousCreate)
            })
            .await;
        assert!(matches!(
            result,
            Err(ProviderError::Api(ApiError::Http(StatusCode::BAD_GATEWAY)))
        ));
    }
    fake.inventory
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .hide_from_list = true;

    let restarted = fake.provider(dir.path())?;
    let pending = restarted.recover_existing_attempts().await?;
    assert_eq!(pending, vec![identity.clone()]);
    assert_eq!(restarted.current_leases().await, 1);
    {
        let mut inventory = fake.inventory.lock().unwrap_or_else(PoisonError::into_inner);
        inventory.hide_from_list = false;
        inventory.lose_delete_response = true;
    }
    assert_eq!(restarted.retry_recovery(&pending).await?, pending);
    assert_eq!(fake.counts(), (1, 1));
    assert_eq!(restarted.current_leases().await, 1);

    assert!(restarted.retry_recovery(&pending).await?.is_empty());
    assert_eq!(restarted.current_leases().await, 0);
    let mut later = payload()?;
    later.lease_id = LeaseId::new("later-lease");
    later
        .target
        .as_mut()
        .ok_or_else(|| anyhow::anyhow!("missing later target"))?
        .attempt_id = DispatchAttemptId::new("later-attempt")?;
    restarted.lease_dispatch(&later).await?;
    assert!(restarted.retry_recovery(&pending).await?.is_empty());
    assert!(restarted.owns(&later.lease_id).await);
    assert_eq!(fake.counts(), (2, 1));
    Ok(())
}

#[tokio::test]
async fn an_expired_exec_retires_the_exact_lease() -> anyhow::Result<()> {
    let (_server, fake) = FakeDocker::start(false).await;
    let dir = tempfile::tempdir()?;
    let provider = fake.provider(dir.path())?;
    let dispatch = payload()?;
    provider.lease_dispatch(&dispatch).await?;
    let command: RunCommandRequest = serde_json::from_value(json!({
        "lease_id": dispatch.lease_id,
        "command": ["/bin/sh", "-c", "sleep 2"],
        "timeout_seconds": 1,
    }))?;
    let identity = identity(&dispatch)?;
    let output = provider.run_command(&identity, &command).await?;
    assert_eq!(
        output,
        trogon_sandbox_contract::CommandOutput {
            exit_code: trogon_sandbox_contract::CommandOutput::TIMED_OUT_EXIT_CODE,
            stdout: Vec::new(),
            stderr: Vec::new(),
            timed_out: true.into(),
            truncated: false.into(),
        }
    );
    assert_eq!(fake.counts(), (1, 1));
    assert_eq!(provider.current_leases().await, 0);
    assert!(matches!(
        provider.run_command(&identity, &command).await,
        Err(ProviderError::NotRunning)
    ));
    let state = provider
        .ledger
        .authority_state(&identity)
        .await?
        .ok_or_else(|| anyhow::anyhow!("missing attempt"))?;
    assert!(state.backend_cleaned);
    assert_eq!(state.phase, trogon_sandbox_protocol::AttemptPhase::CleanupRequested);
    Ok(())
}
