//! Live CRIU checkpoint of a running Docker container, pushed to and pulled from a local OCI registry, then
//! restored into a second running container.
//!
//! ```text
//! cargo test -p trogon-sandbox-docker-worker --test live_checkpoint -- --ignored --nocapture
//! ```
//!
//! The checkpoint tests need Docker: on an engine with no checkpoint endpoint, such as Podman, they print
//! `skipped:` and pass without checking anything.

#![allow(clippy::disallowed_methods, reason = "tests drive the daemon directly")]

mod docker_support;
mod zot_support;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use docker_support::{ALPINE_IMAGE, TestResult, fresh_id, fresh_lease_id, lease_request_on_image};
use trogon_sandbox_contract::{ArtifactType, BootMode, OciArtifactRef, OciImageRef, SnapshotPushTarget};
use trogon_sandbox_docker_worker::snapshot::{layer_is_checkpoint, pull_snapshot_layer, push_checkpoint_artifact};
use trogon_sandbox_docker_worker::{checkpoint_name_from_annotations, gzip_checkpoint, tar_checkpoint_dir};
use trogon_sandbox_protocol::{FreezeOutcome, HeldLease, Provider, ThawOutcome};
use trogon_sandbox_providers::{ContainerRunSpec, DockerEngine, InspectStatus, LocalDockerProvider};
use zot_support::{Zot, build_registry_provider, sleeper_spec, snapshot_lease_with_parent};

// The UUID is generated in PID 1 and survives only in the process environment.
fn checkpoint_workload(name: &str) -> ContainerRunSpec {
    let mut spec = sleeper_spec(name, vec![]);
    spec.cmd_override = Some(vec![
        "sh".into(),
        "-c".into(),
        "export TROGON_PROCESS_MARKER=$(cat /proc/sys/kernel/random/uuid); exec sleep inf".into(),
    ]);
    spec
}

async fn process_marker(id: &str) -> TestResult<uuid::Uuid> {
    let output = tokio::process::Command::new("docker")
        .args(["exec", id, "cat", "/proc/1/environ"])
        .output()
        .await?;
    if !output.status.success() {
        return Err(format!("docker exec failed: {}", String::from_utf8_lossy(&output.stderr)).into());
    }
    let marker = output
        .stdout
        .split(|byte| *byte == 0)
        .find_map(|entry| entry.strip_prefix(b"TROGON_PROCESS_MARKER="))
        .ok_or("PID 1 has no process marker")?;
    Ok(uuid::Uuid::parse_str(std::str::from_utf8(marker)?)?)
}

async fn offline_namespace(id: &str) -> TestResult<String> {
    let output = tokio::process::Command::new("docker")
        .args([
            "exec",
            id,
            "sh",
            "-c",
            r#"test "$(ls /sys/class/net)" = lo && readlink /proc/1/ns/net"#,
        ])
        .output()
        .await?;
    if !output.status.success() {
        return Err("expected an offline network namespace".into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker experimental mode, CRIU, and zot; run with --ignored"]
async fn live_checkpoint_keeps_container_running() -> TestResult {
    if !docker_support::engine_has_checkpoint_endpoint().await? {
        return Ok(());
    }
    let engine = Arc::new(docker_support::engine().await?);
    if !engine.experimental_enabled().await? {
        return Err("enable the Docker daemon experimental mode to checkpoint a running container".into());
    }

    let zot = Zot::start().await?;
    let provider = LocalDockerProvider::new(
        Arc::clone(&engine) as Arc<dyn DockerEngine>,
        docker_support::EGRESS_PROXY_IMAGE.to_string(),
    );

    let mut worker = build_registry_provider(&zot, Default::default()).await?;
    let worker_mut = Arc::get_mut(&mut worker.provider).ok_or("shared test provider before probe")?;
    worker_mut.probe_live_checkpoint().await?;
    assert!(worker.live_checkpoint_support().is_supported());
    let lease_id = docker_support::fresh_lease_id();

    let container_id = engine
        .create_and_start(checkpoint_workload("live-chk"))
        .await?
        .container_id;
    let checkpoint_name = format!("trogon-chk-{}", fresh_id());
    let checkpoint_dir = tempfile::tempdir()?;

    let mut bind_source = None;
    let result = async {
        let marker = process_marker(&container_id).await?;
        provider
            .checkpoint_running(
                &container_id,
                &checkpoint_name,
                &checkpoint_dir.path().to_string_lossy(),
            )
            .await?;
        assert_eq!(
            engine.inspect(&container_id).await?,
            InspectStatus::Running,
            "container must stay running after leave-running checkpoint"
        );

        let gz_tar = gzip_checkpoint(&tar_checkpoint_dir(checkpoint_dir.path())?)?;
        let oci = zot.oci_client()?;
        let (artifact_ref, bytes) = push_checkpoint_artifact(
            &oci,
            &zot.registry,
            "snapshots/test/docker-live-checkpoint",
            gz_tar,
            &checkpoint_name,
        )
        .await?;
        assert!(bytes > 0);
        assert_eq!(artifact_ref.artifact_type, ArtifactType::SandboxRootfsV1);

        let pulled = pull_snapshot_layer(&oci, &artifact_ref).await?;
        assert!(layer_is_checkpoint(&pulled.annotations));
        assert_eq!(
            checkpoint_name_from_annotations(&pulled.annotations).as_deref(),
            Some(checkpoint_name.as_str())
        );

        let request = snapshot_lease_with_parent(
            &artifact_ref,
            "checkpoint-test",
            Some(OciImageRef::parse_unqualified(docker_support::ALPINE_IMAGE)),
        )?;
        let restored = worker.lease(&request, &lease_id).await?.sandbox_id.to_string();

        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(engine.inspect(&restored).await?, InspectStatus::Running);
        assert_eq!(
            process_marker(&restored).await?,
            marker,
            "restore must resume the checkpointed PID 1"
        );
        assert_eq!(
            process_marker(&container_id).await?,
            marker,
            "source must still serve execs after restore"
        );
        bind_source = engine
            .client()
            .inspect_container(&restored, None)
            .await?
            .mounts
            .unwrap_or_default()
            .into_iter()
            .find(|mount| mount.destination.as_deref() == Some("/etc/hosts"))
            .and_then(|mount| mount.source)
            .map(PathBuf::from);
        assert!(bind_source.as_ref().is_some_and(|path| path.is_file()));
        let source_net = offline_namespace(&container_id).await?;
        let restored_net = offline_namespace(&restored).await?;
        assert_ne!(source_net, restored_net);
        assert_ne!(std::fs::read_link("/proc/self/ns/net")?.to_string_lossy(), restored_net);
        eprintln!(
            "source and restore retained PID 1 marker {marker}, with loopback only in {source_net} and {restored_net}"
        );
        TestResult::Ok(())
    }
    .await;

    let _ = engine.kill(&container_id).await;
    worker.cancel(&lease_id).await?;
    if let Some(path) = bind_source {
        tokio::time::timeout(Duration::from_secs(10), async {
            while path.exists() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await?;
    }
    result
}

async fn docker(args: &[&str]) -> TestResult<String> {
    let output = tokio::process::Command::new("docker").args(args).output().await?;
    if !output.status.success() {
        return Err(format!("docker {args:?}: {}", String::from_utf8_lossy(&output.stderr)).into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

/// A lease an authority freeze already paused is checkpointed as it is, stays
/// paused for that freeze to thaw, and its checkpoint still restores.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker experimental mode, CRIU, and zot; run with --ignored"]
async fn frozen_lease_checkpoints_and_stays_frozen() -> TestResult {
    if !docker_support::engine_has_checkpoint_endpoint().await? {
        return Ok(());
    }
    let zot = Zot::start().await?;
    let mut worker = build_registry_provider(&zot, Default::default()).await?;
    Arc::get_mut(&mut worker.provider)
        .ok_or("shared test provider before probe")?
        .probe_live_checkpoint()
        .await?;
    let source = fresh_lease_id();
    let child = fresh_lease_id();
    let result = async {
        let request = lease_request_on_image("checkpoint-test", BootMode::Bare, ALPINE_IMAGE)?;
        let container = worker.lease(&request, &source).await?.sandbox_id.to_string();
        let marker = fresh_id();
        docker(&[
            "exec",
            &container,
            "sh",
            "-c",
            &format!("echo {marker} > /var/tmp/marker"),
        ])
        .await?;
        let held = worker
            .authority_held_leases()
            .await?
            .into_iter()
            .find(|held| matches!(held, HeldLease::Provider { lease_id, .. } if *lease_id == source))
            .ok_or("source lease is not held")?;
        assert_eq!(worker.authority_freeze(&held).await?, FreezeOutcome::Frozen);

        let target = SnapshotPushTarget {
            registry: zot.registry.clone(),
            repository: "snapshots/test/frozen-checkpoint".into(),
            artifact_type: ArtifactType::SandboxRootfsV1,
        };
        let receipt = worker.checkpoint_for_lease(&source, &target).await?;
        assert_eq!(
            docker(&["inspect", "--format", "{{.State.Paused}}", &container]).await?,
            "true",
            "checkpoint must leave an authority freeze in place"
        );
        assert_eq!(worker.authority_thaw(&held).await?, ThawOutcome::Thawed);
        docker(&["exec", &container, "true"]).await?;

        let artifact = OciArtifactRef {
            registry: target.registry,
            repository: target.repository,
            digest: receipt.digest,
            artifact_type: receipt.artifact_type,
        };
        let pushed = pull_snapshot_layer(&zot.oci_client()?, &artifact).await?;
        assert!(
            pushed.annotations.contains_key("trogon.docker.checkpoint.encryption"),
            "the pushed checkpoint must be encrypted"
        );
        let request = snapshot_lease_with_parent(
            &artifact,
            "checkpoint-test",
            Some(OciImageRef::parse_unqualified(ALPINE_IMAGE)),
        )?;
        let restored = worker.lease(&request, &child).await?.sandbox_id.to_string();
        assert_eq!(docker(&["exec", &restored, "cat", "/var/tmp/marker"]).await?, marker);
        TestResult::Ok(())
    }
    .await;
    let cleanup = [worker.cancel(&child).await, worker.cancel(&source).await];
    result?;
    for cancelled in cleanup {
        cancelled?;
    }
    Ok(())
}

/// The startup sweep removes this worker's leftover checkpoint tags and leaves
/// tags in other scopes alone.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and zot; run with --ignored"]
async fn startup_sweep_removes_only_this_scope() -> TestResult {
    let zot = Zot::start().await?;
    let mut worker = build_registry_provider(&zot, Default::default()).await?;
    let scope = fresh_id();
    Arc::get_mut(&mut worker.provider)
        .ok_or("shared test provider before scoping")?
        .scope_checkpoint_images(scope.clone());
    let mine = format!("trogon-sandbox-live:{scope}-{}", fresh_id());
    let other = format!("trogon-sandbox-live:{}-{}", fresh_id(), fresh_id());
    // Podman's reference filter matches on the short name, so it lists this one too.
    let elsewhere = format!("registry.example.com/trogon-sandbox-live:{scope}-{}", fresh_id());
    for tag in [&mine, &other, &elsewhere] {
        docker(&["tag", ALPINE_IMAGE, tag]).await?;
    }
    let result = async {
        assert_eq!(worker.sweep_checkpoint_images().await?, 1);
        assert!(
            docker(&["image", "inspect", &mine]).await.is_err(),
            "own leftover tag survived"
        );
        docker(&["image", "inspect", &other]).await?;
        docker(&["image", "inspect", &elsewhere]).await?;
        TestResult::Ok(())
    }
    .await;
    let _ = docker(&["rmi", &mine]).await;
    docker(&["rmi", &other, &elsewhere]).await?;
    result
}
