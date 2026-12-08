use std::time::Duration;

use anyhow::{Context, Result, ensure};
use reqwest::Url;
use serde_json::json;
use trogon_sandbox_contract::{
    CancelIntent, Digest, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseEpoch, LeaseId, OciImageRef,
    ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind, ReadFileRequest,
    RunCommandRequest, SandboxFileWrite, WriteFilesRequest,
};
use trogon_sandbox_docker_sandboxes_worker::DockerSandboxesProvider;
use trogon_sandbox_docker_sandboxes_worker::api::{CloudApi, SandboxId};
use trogon_std::env::{ReadEnv, SystemEnv};

#[tokio::test]
#[ignore = "requires a Docker Cloud Sandboxes account and provisions a billed sandbox"]
async fn cloud_lease_runs_a_command_round_trips_a_file_and_cleans_up() -> Result<()> {
    verify_live_lease(None).await
}

#[tokio::test]
#[ignore = "requires a Docker Cloud Sandboxes account and provisions a billed sandbox"]
async fn cloud_digest_lease_expires_and_recovers() -> Result<()> {
    let digest = SystemEnv
        .var("DOCKER_SANDBOXES_TEST_UBUNTU_DIGEST")
        .context("DOCKER_SANDBOXES_TEST_UBUNTU_DIGEST is required")?;
    verify_live_lease(Some(Digest::new(digest)?)).await
}

async fn verify_live_lease(digest: Option<Digest>) -> Result<()> {
    let docker_id = SystemEnv
        .var("DOCKER_SANDBOXES_USER")
        .context("DOCKER_SANDBOXES_USER is required")?;
    let pat = SystemEnv
        .var("DOCKER_SANDBOXES_PAT")
        .context("DOCKER_SANDBOXES_PAT is required")?;
    let origin = SystemEnv.var("TROGON_SANDBOX_DOCKER_SANDBOXES_ENDPOINT_ORIGIN").ok();
    let domain = SystemEnv.var("TROGON_SANDBOX_DOCKER_SANDBOXES_ENDPOINT_DOMAIN").ok();
    let api = match (origin, domain) {
        (Some(origin), None) => CloudApi::with_docker_pat(&docker_id, &pat, Url::parse(&origin)?)?,
        (None, Some(domain)) => CloudApi::with_docker_pat_endpoint_subdomains(&docker_id, &pat, Url::parse(&domain)?)?,
        _ => anyhow::bail!("specify exactly one trusted Docker sandbox endpoint origin or domain"),
    };
    let state = tempfile::Builder::new().prefix("docker-cloud-smoke-").tempdir()?;
    let worker = DockerSandboxesProvider::new(api.clone(), state.path(), None, 1, Duration::from_secs(90))?;
    let lease = state
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .context("test state directory must have a UTF-8 name")?;
    let identity = LeaseAttemptIdentity {
        lease_id: LeaseId::new(lease),
        provider: ProviderKind::DockerSandboxes,
        target: DispatchTarget {
            worker_id: worker.worker_id().clone(),
            attempt_id: DispatchAttemptId::new(lease)?,
            epoch: Some(LeaseEpoch::FIRST),
        },
    };
    let verify_expiry = digest.is_some();
    let reference = OciImageRef {
        registry: "docker.io".to_owned(),
        repository: "library/ubuntu".to_owned(),
        tag: (!verify_expiry).then(|| "24.04".to_owned()),
        digest,
    };
    let request = serde_json::from_value(json!({
        "tenant": "live-test",
        "provider_pref": ["docker_sandboxes"],
        "spec": {
            "image": {"kind": "registry", "reference": reference},
            "workspace": {"empty": {}},
            "cpu_seconds": 10,
            "memory_mib": 512,
            "env": {},
        },
        "ttl_seconds": if verify_expiry { 30 } else { 300 },
        "idempotency_key": lease,
        "persistent": false,
    }))?;
    let dispatch = ProviderDispatchPayload {
        request,
        lease_id: identity.lease_id.clone(),
        correlation_id: None,
        resolved_drives: Vec::new(),
        target: Some(identity.target.clone()),
    };
    let grant = match worker.lease_dispatch(&dispatch).await {
        Ok(grant) => grant,
        Err(error) => {
            if worker.recover().await.is_err() {
                let state = state.keep();
                return Err(error).context(format!(
                    "Docker cleanup is pending; ledger retained at {}",
                    state.display()
                ));
            }
            return Err(error.into());
        }
    };
    let sandbox = SandboxId::new(grant.sandbox_id.as_str())?;
    let mut operations = verify_operations(&worker, &identity).await;
    let worker = if verify_expiry && operations.is_ok() {
        operations = wait_for_native_expiry(&api, &sandbox).await;
        drop(worker);
        let recovered = match DockerSandboxesProvider::new(api.clone(), state.path(), None, 1, Duration::from_secs(90))
        {
            Ok(recovered) => recovered,
            Err(error) => {
                let state = state.keep();
                return Err(error).context(format!(
                    "Docker recovery could not start; ledger retained at {}",
                    state.display()
                ));
            }
        };
        if let Err(error) = recovered.recover().await {
            let state = state.keep();
            return Err(error).context(format!(
                "Docker recovery is pending; ledger retained at {}",
                state.display()
            ));
        }
        recovered
    } else {
        worker
    };
    let cleanup = ProviderCleanupRequest {
        identity,
        intent: CancelIntent::Release,
    };
    let confirmed = match worker.cleanup(&cleanup, Some(&dispatch.request.tenant)).await {
        ProviderCleanupResponse::Cleaned { .. } => {
            matches!(api.get(&sandbox).await, Ok(None))
        }
        _ => false,
    };
    if !confirmed {
        let state = state.keep();
        anyhow::bail!("Docker cleanup is unconfirmed; ledger retained at {}", state.display());
    }
    operations
}

async fn wait_for_native_expiry(api: &CloudApi, sandbox: &SandboxId) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(90), async {
        loop {
            if api.get(sandbox).await?.is_none() {
                return Ok::<(), anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .context("Docker did not delete the sandbox after its native TTL")?
}

async fn verify_operations(worker: &DockerSandboxesProvider, identity: &LeaseAttemptIdentity) -> Result<()> {
    let lease = &identity.lease_id;
    let command: RunCommandRequest = serde_json::from_value(json!({
        "lease_id": lease, "command": ["/bin/echo", "docker-sandboxes-ok"], "timeout_seconds": 10
    }))?;
    let output = worker.run_command(identity, &command).await?;
    ensure!(
        output.exit_code == 0 && output.stdout == b"docker-sandboxes-ok\n",
        "unexpected Docker command result"
    );
    let path = "/tmp/trogon-cloud-smoke";
    let content = vec![0, 255, 10];
    worker
        .write_files(
            identity,
            WriteFilesRequest {
                lease_id: lease.clone(),
                files: vec![SandboxFileWrite {
                    path: path.to_owned(),
                    content: content.clone(),
                    mode: Some(0o600),
                }],
                as_user: None,
            },
        )
        .await?;
    let read = worker
        .read_file(
            identity,
            &ReadFileRequest {
                lease_id: lease.clone(),
                path: path.to_owned(),
                as_user: None,
            },
        )
        .await?;
    ensure!(read == content, "Docker file round trip changed binary content");
    Ok(())
}
