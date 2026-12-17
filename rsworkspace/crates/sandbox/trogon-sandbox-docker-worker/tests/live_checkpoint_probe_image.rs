//! The live checkpoint probe on a daemon that does not have the worker's default image yet.

mod docker_support;

use std::sync::Arc;

use bollard::query_parameters::RemoveImageOptions;
use docker_support::{TestResult, build_provider};
use trogon_sandbox_providers::BollardEngine;

/// No other test uses this tag, so removing it cannot disturb a concurrent run. It stands in for a default image
/// that a fresh daemon has not pulled.
const PROBE_IMAGE: &str = "alpine:3.19";

/// The Engine API never pulls on a create, so a probe that starts its container from an absent default image fails
/// with `404 No such image` and leaves live checkpoints off until the worker restarts.
#[tokio::test(flavor = "multi_thread")]
async fn the_probe_pulls_a_default_image_the_daemon_does_not_have() -> TestResult {
    let engine = BollardEngine::connect()?;
    if !engine.experimental_enabled().await? {
        eprintln!("skipped: the probe returns before it starts a container without experimental mode");
        return Ok(());
    }
    let _ = engine
        .client()
        .remove_image(PROBE_IMAGE, None::<RemoveImageOptions>, None)
        .await;
    assert!(
        engine.client().inspect_image(PROBE_IMAGE).await.is_err(),
        "{PROBE_IMAGE} must be absent before the probe"
    );

    let mut rig = build_provider("probe-image").await?;
    let provider = Arc::get_mut(&mut rig.provider).ok_or("shared test provider before probe")?;
    provider.default_image = PROBE_IMAGE.to_string();
    // The probe may still fail past its container start, as on Podman, which has no checkpoint endpoint.
    let probed = provider.probe_live_checkpoint().await;

    if let Err(error) = &probed {
        let message = format!("{error:#}");
        assert!(
            !message.contains("No such image") && !message.contains("image not known"),
            "the probe failed on the missing image: {message}"
        );
    }
    assert!(
        engine.client().inspect_image(PROBE_IMAGE).await.is_ok(),
        "the probe did not pull {PROBE_IMAGE}: {probed:?}"
    );
    Ok(())
}
