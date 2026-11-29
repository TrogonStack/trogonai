//! Live CRIU checkpoint of a running Docker container, pushed to and pulled from a local OCI registry, then
//! restored into a second running container.
//!
//! ```text
//! cargo test -p trogon-sandbox-docker-worker --test live_checkpoint -- --ignored --nocapture
//! ```

mod docker_support;
mod zot_support;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use docker_support::{TestResult, fresh_id};
use trogon_sandbox_contract::{ArtifactType, OciImageRef};
use trogon_sandbox_docker_worker::snapshot::{layer_is_checkpoint, pull_snapshot_layer, push_checkpoint_artifact};
use trogon_sandbox_docker_worker::{checkpoint_name_from_annotations, gzip_checkpoint, tar_checkpoint_dir};
use trogon_sandbox_protocol::Provider;
use trogon_sandbox_providers::{BollardEngine, ContainerRunSpec, DockerEngine, InspectStatus, LocalDockerProvider};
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
    let engine = Arc::new(BollardEngine::connect()?);
    if !engine.experimental_enabled().await? {
        return Err("enable the Docker daemon experimental mode to checkpoint a running container".into());
    }

    let zot = Zot::start().await?;
    let provider = LocalDockerProvider::new(
        Arc::clone(&engine) as Arc<dyn DockerEngine>,
        "sandbox-egress-proxyd:dev".to_string(),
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
