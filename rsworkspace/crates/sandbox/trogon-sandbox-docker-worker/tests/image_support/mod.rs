//! Makes sure an image is on the Docker daemon before a test creates a container from it by hand.
#![allow(dead_code, reason = "shared test support; every binary uses a different subset")]

use anyhow::Context;
use bollard::Docker;
use bollard::errors::Error;
use bollard::models::ImageInspect;
use bollard::query_parameters::CreateImageOptionsBuilder;
use futures::StreamExt;

/// Inspects `reference`, pulling it through the daemon first when the daemon does not have it.
///
/// Test runners start without images, and the Engine API never pulls on a create.
pub async fn ensure_image(docker: &Docker, reference: &str) -> anyhow::Result<ImageInspect> {
    match docker.inspect_image(reference).await {
        Err(Error::DockerResponseServerError { status_code: 404, .. }) => {
            let options = CreateImageOptionsBuilder::default().from_image(reference).build();
            // A pull outlives the short request timeout the tests give their clients.
            let docker = docker.clone().with_timeout(std::time::Duration::from_secs(600));
            let mut pull = docker.create_image(Some(options), None, None);
            while let Some(progress) = pull.next().await {
                progress.with_context(|| format!("pull {reference}"))?;
            }
            Ok(docker.inspect_image(reference).await?)
        }
        other => Ok(other?),
    }
}
