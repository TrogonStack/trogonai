use super::*;
use bollard::models::{ContainerCreateBody, HostConfig};
use bollard::query_parameters::{CreateContainerOptionsBuilder, RemoveContainerOptionsBuilder};
use futures::TryStreamExt;
use serde_json::json;
use std::fs;
use std::process::Command;
use std::time::Duration;
use trogon_sandbox_contract::{
    CancelIntent, DispatchTarget, LeaseEpoch, LeaseId, ProviderCleanupRequest, ProviderCleanupResponse, ProviderKind,
    ProviderLease, SandboxId, SandboxSpec,
};
use trogon_sandbox_providers::BollardEngine;
use trogon_sandbox_workspace_slots::SlotStatus;

fn git(path: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.test"])
        .arg("-C")
        .arg(path)
        .args(args)
        .output()?;
    ensure!(output.status.success(), "Git fixture setup failed");
    Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
}

#[tokio::test]
#[ignore = "requires the local Docker daemon and cached alpine:3.20"]
async fn docker_reconciles_slots_only_after_exact_containers_are_removed() -> crate::support_tests::TestResult {
    let docker = Docker::connect_with_defaults()?;
    docker.inspect_image("alpine:3.20").await?;
    let engine = BollardEngine::connect()?;
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let upstream = root.join("upstream");
    fs::create_dir(&upstream)?;
    git(&upstream, &["init", "--initial-branch=main"])?;
    fs::write(upstream.join("fixture.txt"), "guest workspace fixture\n")?;
    git(&upstream, &["add", "."])?;
    git(&upstream, &["commit", "-m", "Workspace fixture"])?;
    let commit = git(&upstream, &["rev-parse", "HEAD"])?;
    let config_file = root.join("pool.json");
    let config = json!({"root": root.join("pool"), "slot_count": 1, "repositories": {"fixture": upstream}});
    fs::write(&config_file, serde_json::to_vec(&config)?)?;
    let pool = SlotPool::initialize(serde_json::from_value(config)?)?;
    let state_dir = root.join("state");
    fs::create_dir(&state_dir)?;
    let ledger_file = state_dir.join("attempts.sqlite");
    let ledger = AttemptLedger::open(ledger_file.clone(), ProviderKind::LocalDocker, None)?;
    let mut parts = crate::support_tests::spec_parts()?;
    parts.workspace = WorkspaceSource::Clone {
        url: upstream
            .to_str()
            .context("fixture Git source must be UTF-8")?
            .to_owned(),
        sha: commit,
        base_sha: None,
        auth: CloneAuth::None(Default::default()),
    };
    let mut request =
        crate::support_tests::lease_request_with("workspace-slot-live-fixture", SandboxSpec::new(parts)?)?;
    let owner = format!("workspace-slot-fixture-{}", uuid::Uuid::new_v4().simple());
    let identity = LeaseAttemptIdentity {
        lease_id: LeaseId::new("workspace-slot-fixture"),
        provider: ProviderKind::LocalDocker,
        target: DispatchTarget {
            worker_id: ledger.worker_id().clone(),
            attempt_id: "workspace-slot-fixture-attempt".parse()?,
            epoch: Some(LeaseEpoch::FIRST),
        },
    };
    let labels = [
        (DOCKER_LABEL_OWNER, owner.as_str()),
        (DOCKER_LABEL_LEASE_ID, identity.lease_id.as_str()),
        (DOCKER_LABEL_ATTEMPT_ID, identity.target.attempt_id.as_str()),
    ];
    let owned_labels = || {
        labels
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect()
    };
    let slots = Arc::new(
        WorkspaceSlots::open(
            &config_file,
            &state_dir,
            request.tenant.clone(),
            owner.clone(),
            ledger.worker_id().clone(),
            &docker,
        )
        .await?,
    );
    let fixture = async {
        let original_tenant = request.tenant.clone();
        request.tenant = "other-tenant".parse()?;
        ensure!(slots.prepare(&request, Some(&identity), &docker).await?.is_none(), "other tenant acquired a workspace");
        request.tenant = original_tenant;
        ensure!(slots.prepare(&request, None, &docker).await?.is_none(), "legacy request acquired a workspace");

        let receipt = ledger.dispatch(&identity, &request.tenant, || async {
            let reservation = slots.prepare(&request, Some(&identity), &docker).await?
                .context("matched request did not reserve a slot")?;
            let workload = docker.create_container(
                Some(CreateContainerOptionsBuilder::new().name(&owner).build()),
                ContainerCreateBody {
                    image: Some("alpine:3.20".into()),
                    cmd: Some(vec![
                        "sh".into(), "-ec".into(),
                        "test \"$(cat /workspace/fixture.txt)\" = 'guest workspace fixture' && ! touch /workspace/should-fail".into(),
                    ]),
                    labels: Some(owned_labels()),
                    host_config: Some(HostConfig {
                        binds: Some(vec![format!("{}:/workspace:ro", reservation.path.display())]),
                        cap_drop: Some(vec!["ALL".into()]),
                        network_mode: Some("none".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ).await?;
            docker.start_container(&workload.id, None).await?;
            let exits = tokio::time::timeout(
                Duration::from_secs(10),
                docker.wait_container(&workload.id, None).try_collect::<Vec<_>>(),
            ).await??;
            ensure!(exits.last().is_some_and(|exit| exit.status_code == 0), "isolated fixture could not read its slot read-only");
            slots.record_launch(&docker, &identity, &request.tenant, &reservation, &workload.id, None).await?;
            Ok::<_, anyhow::Error>(ProviderLease {
                sandbox_id: SandboxId::new(workload.id)?,
                evidence_subject: "workspace-slot-fixture".into(),
                worker_id: Some(identity.target.worker_id.clone()),
                attempt_id: Some(identity.target.attempt_id.clone()),
                epoch: identity.target.epoch,
            })
        }).await?;

        let cleaned = ledger.cleanup(
            &ProviderCleanupRequest { identity: identity.clone(), intent: CancelIntent::Release },
            Some(&request.tenant),
            |_| async { Ok::<_, anyhow::Error>(()) },
        ).await;
        ensure!(matches!(cleaned, ProviderCleanupResponse::Cleaned { .. }), "fixture release was not acknowledged");
        slots.reconcile(&docker, &engine, &ledger, false).await?;
        ensure!(pool.status()?[0].status == SlotStatus::Ready, "stopped container freed the slot before removal");

        let earlier = docker.create_container(
            Some(CreateContainerOptionsBuilder::new().name(&format!("{owner}-earlier")).build()),
            ContainerCreateBody {
                image: Some("alpine:3.20".into()),
                labels: Some(owned_labels()),
                host_config: Some(HostConfig { network_mode: Some("none".into()), ..Default::default() }),
                ..Default::default()
            },
        ).await?;
        engine.remove(receipt.sandbox_id.as_str()).await?;
        slots.reconcile(&docker, &engine, &ledger, false).await?;
        ensure!(pool.status()?[0].status == SlotStatus::Ready, "another container of the exact attempt remained");

        drop(slots);
        drop(ledger);
        let ledger = AttemptLedger::open(ledger_file, ProviderKind::LocalDocker, None)?;
        let slots = Arc::new(WorkspaceSlots::open(
            &config_file, &state_dir, request.tenant.clone(), owner.clone(), ledger.worker_id().clone(), &docker,
        ).await?);
        docker.remove_container(
            &earlier.id,
            Some(RemoveContainerOptionsBuilder::new().force(true).build()),
        ).await?;
        slots.reconcile(&docker, &engine, &ledger, true).await?;
        ensure!(pool.status()?[0].status == SlotStatus::Free, "recovered attempt did not return the slot after confirmed Docker removal");
        ensure!(slots.journal.records()?.is_empty(), "retired reservation remained in the journal");

        let mut interrupted = identity.clone();
        interrupted.lease_id = LeaseId::new("interrupted-workspace-slot-fixture");
        interrupted.target.attempt_id = "interrupted-fixture-attempt".parse()?;
        interrupted.target.epoch = Some(LeaseEpoch::new(2)?);
        let lost = ledger.dispatch(&interrupted, &request.tenant, || async {
            slots.prepare(&request, Some(&interrupted), &docker).await?
                .context("interrupted attempt did not reserve a slot")?;
            anyhow::bail!("fixture stopped before creating a container");
        }).await;
        let Err(interrupted_error) = lost else {
            anyhow::bail!("interrupted attempt granted a lease");
        };
        ensure!(
            pool.status()?[0].status == SlotStatus::Ready,
            "interrupted attempt did not retain a reservation: {interrupted_error:#}"
        );
        let ledger_path = state_dir.join("attempts.sqlite");
        drop(slots);
        drop(ledger);
        let ledger = AttemptLedger::open(ledger_path, ProviderKind::LocalDocker, None)?;
        let slots = Arc::new(WorkspaceSlots::open(
            &config_file, &state_dir, request.tenant.clone(), owner.clone(), ledger.worker_id().clone(), &docker,
        ).await?);
        slots.reconcile(&docker, &engine, &ledger, true).await?;
        ensure!(pool.status()?[0].status == SlotStatus::Free, "recovery did not settle the unreceipted slot");
        Ok::<_, anyhow::Error>(())
    }.await;

    for container in engine.list_by_labels(&labels).await? {
        engine.remove(&container).await?;
    }
    fixture?;
    Ok(())
}
