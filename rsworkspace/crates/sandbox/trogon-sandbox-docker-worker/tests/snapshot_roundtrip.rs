//! Snapshot push/restore round-trip via a local OCI registry and bollard.

mod docker_support;
mod zot_support;

use std::sync::Arc;
use std::time::Duration;

use docker_support::{ALPINE_IMAGE, TestResult, fresh_id};
use trogon_sandbox_contract::ArtifactType;
use trogon_sandbox_docker_worker::snapshot::{gunzip_tar, gzip_tar, pull_rootfs_layer, push_rootfs_artifact};
use trogon_sandbox_providers::{DockerEngine, InspectStatus, LocalDockerProvider};
use zot_support::{Zot, sleeper_spec};

#[tokio::test(flavor = "multi_thread")]
async fn snapshot_roundtrip() -> TestResult {
    let zot = Zot::start().await?;
    let oci = zot.oci_client()?;

    let source_engine = Arc::new(docker_support::engine().await?);
    let provider = LocalDockerProvider::new(
        Arc::clone(&source_engine) as Arc<dyn DockerEngine>,
        docker_support::EGRESS_PROXY_IMAGE.to_string(),
    );

    // The Engine API never pulls on a create, and a fresh daemon starts without the image.
    source_engine.ensure_image(ALPINE_IMAGE).await?;

    // The containers are auto-removed, so they need a command that keeps
    // running: alpine's default shell exits at once, and an imported rootfs
    // has no command at all.
    let container_id = source_engine
        .create_and_start(sleeper_spec(
            "snap-roundtrip",
            vec!["SNAP_MARKER=roundtrip".to_string()],
        ))
        .await?
        .container_id;
    tokio::time::sleep(Duration::from_secs(2)).await;

    let raw_tar = provider.commit_and_export_rootfs(&container_id).await;
    let _ = source_engine.kill(&container_id).await;
    let raw_tar = raw_tar?;
    assert!(!raw_tar.is_empty(), "exported rootfs should not be empty");

    let gz_tar = gzip_tar(&raw_tar)?;
    let (artifact_ref, bytes) =
        push_rootfs_artifact(&oci, &zot.registry, "snapshots/test/docker-roundtrip", gz_tar).await?;
    assert!(bytes > 0);

    let pulled_gz = pull_rootfs_layer(&oci, &artifact_ref).await?;
    let restored_tar = gunzip_tar(&pulled_gz)?;
    assert_eq!(restored_tar.len(), raw_tar.len());

    let restore_engine = Arc::new(docker_support::engine().await?);
    let restore_provider = LocalDockerProvider::new(
        Arc::clone(&restore_engine) as Arc<dyn DockerEngine>,
        docker_support::EGRESS_PROXY_IMAGE.to_string(),
    );
    let tag = format!("restored-{}-{}", fresh_id().to_lowercase(), artifact_ref.digest.hex());
    let restored_image = restore_provider
        .import_rootfs_image(&restored_tar, &format!("trogon-sandbox-restore:{tag}"))
        .await?;

    let mut restored_spec = sleeper_spec("snap-restored", vec![]);
    restored_spec.image = restored_image;
    let roundtrip_container = restore_engine.create_and_start(restored_spec).await?.container_id;

    tokio::time::sleep(Duration::from_secs(1)).await;
    let status = restore_engine.inspect(&roundtrip_container).await;
    let _ = restore_engine.kill(&roundtrip_container).await;
    assert_eq!(status?, InspectStatus::Running);
    assert_eq!(artifact_ref.artifact_type, ArtifactType::SandboxRootfsV1);
    Ok(())
}

const STALLED_ENGINE_CHILD: &str = "SNAPSHOT_ROUNDTRIP_STALLED_ENGINE_CHILD";

/// The start runs in a child process, because a process makes its engine client once: there `DOCKER_HOST` is a
/// listener that takes connections and never answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_engine_fails_the_registry_start_at_its_deadline() -> TestResult {
    if trogon_std::env::ReadEnv::var_os(&trogon_std::env::SystemEnv, STALLED_ENGINE_CHILD).is_some() {
        Zot::start_within(Duration::from_secs(2)).await?;
        return Ok(());
    }
    let silent = std::net::TcpListener::bind("127.0.0.1:0")?;
    let child = tokio::process::Command::new(std::env::current_exe()?)
        .args(["--exact", "a_stalled_engine_fails_the_registry_start_at_its_deadline"])
        .env(STALLED_ENGINE_CHILD, "1")
        .env("DOCKER_HOST", format!("tcp://{}", silent.local_addr()?))
        .kill_on_drop(true)
        .output();
    let child = tokio::time::timeout(Duration::from_secs(30), child)
        .await
        .map_err(|_| "the registry start outlived its deadline")??;
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&child.stdout),
        String::from_utf8_lossy(&child.stderr)
    );
    assert!(!child.status.success(), "{output}");
    assert!(
        output.contains("Error: container fixture failed: the Zot registry did not start within 2s: "),
        "{output}"
    );
    Ok(())
}
