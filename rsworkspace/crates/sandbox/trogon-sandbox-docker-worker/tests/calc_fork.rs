//! Live Docker checkpoint conformance for an unsaved LibreOffice Calc workbook.
//! See the worker README for fixture build and privileged test commands.

mod docker_support;
mod zot_support;

use std::num::NonZeroU32;
use std::process::ExitStatus;
use std::sync::Arc;

use anyhow::Context;
use docker_support::{TestResult, engine_has_checkpoint_endpoint, fresh_id, fresh_lease_id, lease_request_on_image};
use futures::future::join_all;
use trogon_sandbox_contract::{
    ArtifactType, BootMode, LeaseRequest, OciArtifactRef, OciImageRef, SandboxSpec, SnapshotPushTarget,
};
use trogon_sandbox_protocol::Provider;
use zot_support::{Zot, build_registry_provider, snapshot_lease_with_parent};

const IMAGE: &str = "localhost/trogon-calc:test";

fn desktop_request(mut request: LeaseRequest) -> TestResult<LeaseRequest> {
    let mut spec = request.spec.into_parts();
    spec.memory_mib = NonZeroU32::new(2048).context("positive desktop memory limit")?;
    request.spec = SandboxSpec::new(spec)?;
    Ok(request)
}

#[derive(Debug, thiserror::Error)]
enum WorkbookError {
    #[error("could not run workbook {action} on {container}: {source}")]
    Run {
        action: String,
        container: String,
        #[source]
        source: std::io::Error,
    },
    #[error("workbook {action} on {container} exited with {status}: {}", String::from_utf8_lossy(.stderr))]
    Exit {
        action: String,
        container: String,
        status: ExitStatus,
        stderr: Vec<u8>,
    },
}

async fn workbook(container: &str, action: &str, marker: &str, value: Option<&str>) -> Result<(), WorkbookError> {
    let output = tokio::process::Command::new("docker")
        .args([
            "exec",
            container,
            "/usr/bin/python3",
            "/usr/local/share/calc/workbook.py",
            action,
            marker,
        ])
        .args(value)
        .output()
        .await
        .map_err(|source| WorkbookError::Run {
            action: action.to_owned(),
            container: container.to_owned(),
            source,
        })?;
    if !output.status.success() {
        return Err(WorkbookError::Exit {
            action: action.to_owned(),
            container: container.to_owned(),
            status: output.status,
            stderr: output.stderr,
        });
    }
    Ok(())
}

async fn writer(container: &str, op: &str) -> anyhow::Result<()> {
    let output = tokio::process::Command::new("docker")
        .args([
            "exec",
            container,
            "/usr/bin/python3",
            "/usr/local/share/calc/writer.py",
            op,
        ])
        .output()
        .await?;
    anyhow::ensure!(
        output.status.success(),
        "writer {op}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

enum WorkbookEdits {
    Idle,
    Continuous,
}

async fn image_of(reference: &str, format: &str) -> anyhow::Result<Option<String>> {
    let output = tokio::process::Command::new("docker")
        .args(["inspect", "--format", format, reference])
        .output()
        .await?;
    if !output.status.success() {
        return Ok(None);
    }
    Ok(Some(String::from_utf8(output.stdout)?.trim().to_owned()))
}

/// Docker only untags an image that containers still use, so a restore that
/// releases its image too early leaves it behind after teardown.
async fn assert_images_removed(images: &[String]) -> anyhow::Result<()> {
    let base = image_of(IMAGE, "{{.Id}}").await?.context("inspect Calc base image")?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    for image in images.iter().filter(|image| **image != base) {
        while image_of(image, "{{.Id}}").await?.is_some() {
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "restored checkpoint image {image} remains after teardown"
            );
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
    }
    Ok(())
}

async fn fork_workbook(children: usize, edits: WorkbookEdits) -> TestResult {
    if !engine_has_checkpoint_endpoint().await? {
        return Ok(());
    }
    let registry = Zot::start().await?;
    let mut worker = build_registry_provider(&registry, Default::default()).await?;
    Arc::get_mut(&mut worker.provider)
        .context("provider shared before probe")?
        .probe_live_checkpoint()
        .await?;

    let parent = fresh_lease_id();
    let leases: Vec<_> = (0..children).map(|_| fresh_lease_id()).collect();
    let mut images = Vec::new();
    let result: TestResult = async {
        let source = desktop_request(lease_request_on_image("calc", BootMode::EntrypointDefault, IMAGE)?)?;
        let source = worker.lease(&source, &parent).await?.sandbox_id.to_string();
        let marker = fresh_id();
        workbook(&source, "seed", &marker, None).await?;
        if matches!(edits, WorkbookEdits::Continuous) {
            writer(&source, "start").await?;
        }
        let target = SnapshotPushTarget {
            registry: registry.registry.clone(),
            repository: "snapshots/test/calc".into(),
            artifact_type: ArtifactType::SandboxRootfsV1,
        };
        let receipt = worker
            .checkpoint_for_lease(&parent, &target)
            .await
            .context("checkpoint seeded Calc workbook")?;
        let artifact = OciArtifactRef {
            registry: target.registry,
            repository: target.repository,
            digest: receipt.digest,
            artifact_type: receipt.artifact_type,
        };
        let request = desktop_request(snapshot_lease_with_parent(
            &artifact,
            "calc",
            Some(OciImageRef::parse_unqualified(IMAGE)),
        )?)?;
        // Let every in-flight restore finish before cleanup, even if a sibling fails.
        let restored = join_all(leases.iter().map(|lease| worker.lease(&request, lease))).await;
        let mut workbooks = Vec::new();
        for (index, child) in restored.into_iter().enumerate() {
            let container = child
                .with_context(|| format!("restore Calc child {index} of {children}"))?
                .sandbox_id
                .to_string();
            images.extend(image_of(&container, "{{.Image}}").await?);
            let value = format!("child-{index}");
            workbook(&container, "edit", &marker, Some(&value)).await?;
            workbooks.push((container, value));
        }
        workbook(&source, "edit", &marker, Some("parent")).await?;
        if matches!(edits, WorkbookEdits::Continuous) {
            writer(&source, "verify").await?;
        }
        for (container, value) in &workbooks {
            if matches!(edits, WorkbookEdits::Continuous) {
                writer(container, "verify").await?;
            }
            workbook(container, "verify", &marker, Some(value)).await?;
        }
        workbook(&source, "verify", &marker, Some("parent")).await?;
        Ok(())
    }
    .await;

    let cleanup = join_all(leases.iter().chain([&parent]).map(|lease| worker.cancel(lease))).await;
    result?;
    for cancelled in cleanup {
        cancelled?;
    }
    images.sort();
    images.dedup();
    Ok(assert_images_removed(&images).await?)
}

async fn sh(container: &str, script: &str) -> anyhow::Result<()> {
    let output = tokio::process::Command::new("docker")
        .args(["exec", container, "sh", "-c", script])
        .output()
        .await?;
    anyhow::ensure!(
        output.status.success(),
        "{script} on {container}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// A restored child runs on a temporary image, so its own checkpoint must still
/// restore from the original Calc image after that child is gone, with every
/// generation's files and the unsaved workbook intact.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Linux Docker with CRIU and the Calc fixture image"]
async fn restored_child_checkpoints_again() -> TestResult {
    if !engine_has_checkpoint_endpoint().await? {
        return Ok(());
    }
    let registry = Zot::start().await?;
    let mut worker = build_registry_provider(&registry, Default::default()).await?;
    Arc::get_mut(&mut worker.provider)
        .context("provider shared before probe")?
        .probe_live_checkpoint()
        .await?;

    let leases = [fresh_lease_id(), fresh_lease_id(), fresh_lease_id()];
    let mut images = Vec::new();
    let result: TestResult = async {
        let target = SnapshotPushTarget {
            registry: registry.registry.clone(),
            repository: "snapshots/test/calc".into(),
            artifact_type: ArtifactType::SandboxRootfsV1,
        };
        let marker = fresh_id();
        let mut request = desktop_request(lease_request_on_image("calc", BootMode::EntrypointDefault, IMAGE)?)?;
        for (generation, lease) in leases.iter().enumerate() {
            let container = worker.lease(&request, lease).await?.sandbox_id.to_string();
            images.extend(image_of(&container, "{{.Image}}").await?);
            if generation == 0 {
                workbook(&container, "seed", &marker, None).await?;
                workbook(&container, "edit", &marker, Some("generation-0")).await?;
            } else {
                workbook(&container, "verify", &marker, Some("generation-0")).await?;
            }
            for earlier in 0..generation {
                sh(
                    &container,
                    &format!("test \"$(cat /var/tmp/generation-{earlier})\" = {marker}"),
                )
                .await?;
            }
            sh(&container, &format!("echo {marker} > /var/tmp/generation-{generation}")).await?;
            let receipt = worker
                .checkpoint_for_lease(lease, &target)
                .await
                .with_context(|| format!("checkpoint Calc generation {generation}"))?;
            if generation > 0 {
                // The next generation must not depend on this one's temporary image.
                worker.cancel(&leases[generation - 1]).await?;
            }
            let artifact = OciArtifactRef {
                registry: target.registry.clone(),
                repository: target.repository.clone(),
                digest: receipt.digest,
                artifact_type: receipt.artifact_type,
            };
            request = desktop_request(snapshot_lease_with_parent(
                &artifact,
                "calc",
                Some(OciImageRef::parse_unqualified(IMAGE)),
            )?)?;
        }
        Ok(())
    }
    .await;

    let cleanup = join_all(leases.iter().map(|lease| worker.cancel(lease))).await;
    result?;
    for cancelled in cleanup {
        cancelled?;
    }
    images.sort();
    images.dedup();
    Ok(assert_images_removed(&images).await?)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Linux Docker with CRIU and the Calc fixture image"]
async fn four_children_retain_independent_edits() -> TestResult {
    fork_workbook(4, WorkbookEdits::Idle).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Linux Docker with CRIU and the Calc fixture image"]
async fn eight_children_retain_independent_edits() -> TestResult {
    fork_workbook(8, WorkbookEdits::Idle).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Linux Docker with CRIU and the Calc fixture image"]
async fn active_workbook_and_writable_layer_resume_together() -> TestResult {
    fork_workbook(1, WorkbookEdits::Continuous).await
}
