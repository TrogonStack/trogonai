use async_trait::async_trait;
use trogon_sandbox_contract::OciImageRef;
use trogon_sandbox_oci::{ImageReadiness, OciClient, OciError};

use super::ImageReadinessChecker;

pub struct OciImageReadinessChecker {
    client: OciClient,
}

impl OciImageReadinessChecker {
    pub fn new(client: OciClient) -> Self {
        Self { client }
    }
}

#[async_trait]
impl ImageReadinessChecker for OciImageReadinessChecker {
    async fn check(&self, image: &OciImageRef) -> anyhow::Result<ImageReadiness> {
        match self.client.resolve_image_readiness(image).await {
            Ok(readiness) => Ok(readiness),
            // The image may still be propagating to the registry, or the request
            // failed in flight; neither rules out the lease ever succeeding, so
            // the lease is refused as still preparing. Any other error is
            // returned, and the lease policy treats a failed check as ready
            // (fail-open).
            Err(e @ (OciError::NotFound(_) | OciError::Network(_))) => {
                Ok(ImageReadiness::Preparing { reason: e.to_string() })
            }
            Err(e) => Err(e.into()),
        }
    }
}
