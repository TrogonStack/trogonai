use async_trait::async_trait;
use trogon_sandbox_contract::OciImageRef;
use trogon_sandbox_oci::{ArtifactPullLimits, OciClient};

use crate::{FetchedGuest, GuestRegistryPolicy, GuestSource, GuestSourceError};

/// Pulls guests from an OCI registry, within fixed size and time bounds.
pub struct RegistryGuestSource {
    client: OciClient,
    loopback: OciClient,
    limits: ArtifactPullLimits,
    policy: GuestRegistryPolicy,
}

impl RegistryGuestSource {
    pub fn new(
        client: OciClient,
        loopback: OciClient,
        limits: ArtifactPullLimits,
        policy: GuestRegistryPolicy,
    ) -> Self {
        Self {
            client,
            loopback,
            limits,
            policy,
        }
    }
}

#[async_trait]
impl GuestSource for RegistryGuestSource {
    async fn fetch(&self, image: &OciImageRef) -> Result<FetchedGuest, GuestSourceError> {
        self.policy.check(&image.registry)?;
        let client = if self.policy.allows_loopback_http(&image.registry) {
            &self.loopback
        } else {
            &self.client
        };
        let (bytes, digest) = client
            .pull_wasm_component(image, self.limits)
            .await
            .map_err(|error| GuestSourceError::Pull(Box::new(error)))?;
        Ok(FetchedGuest {
            bytes,
            digest: digest.to_string(),
        })
    }
}
