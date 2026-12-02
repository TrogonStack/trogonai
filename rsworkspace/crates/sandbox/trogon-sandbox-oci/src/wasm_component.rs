use tokio::time::Instant;
use trogon_sandbox_contract::{Digest, OciImageRef};

use crate::constants::WASM_COMPONENT_LAYER_MEDIA_TYPE;
use crate::container::image_manifest;
use crate::index_platform::IndexPlatform;
use crate::pull::{check_layer_budget, pull_layers};
use crate::references::image_reference;
use crate::{ArtifactPullLimits, OciClient, OciError, RegistryHost};

impl OciClient {
    /// Pulls a WebAssembly component image and returns the bytes of its single `application/wasm`
    /// layer, verified against the layer digest. An image index resolves to its `wasm` entry
    /// (OS `wasip2`, `wasi` or `wasip1`), never to a `linux/amd64` one.
    ///
    /// Reads go through the same bounded transport as [`Self::pull_artifact_bounded`]: the manifest,
    /// the token and each blob stop at the budget in `limits`, redirects are never followed for
    /// metadata and credentials go only to the registry origin. Unlike an artifact pull, the image
    /// need not declare a sandbox artifact type, because a component image is an ordinary OCI image.
    pub async fn pull_wasm_component(
        &self,
        image: &OciImageRef,
        limits: ArtifactPullLimits,
    ) -> Result<(Vec<u8>, Digest), OciError> {
        tokio::time::timeout(limits.timeout, self.pull_wasm_component_inner(image, limits))
            .await
            .map_err(|_| OciError::RegistryRejected("bounded wasm component pull timed out".into()))?
    }

    async fn pull_wasm_component_inner(
        &self,
        image: &OciImageRef,
        limits: ArtifactPullLimits,
    ) -> Result<(Vec<u8>, Digest), OciError> {
        RegistryHost::new(&image.registry)?;
        let reference = image_reference(image)?;
        let auth = self.registry_auth(reference.resolve_registry())?;
        let mut transport = self.transport(&reference, auth, Instant::now() + limits.timeout)?;
        let selector = image
            .digest
            .as_ref()
            .map(Digest::as_str)
            .or(image.tag.as_deref())
            .unwrap_or("latest");
        let (_, digest, manifest) = image_manifest(&mut transport, selector, IndexPlatform::Wasm).await?;
        check_layer_budget(&manifest, limits)?;
        let mut wasm = manifest
            .layers
            .iter()
            .filter(|layer| layer.media_type == WASM_COMPONENT_LAYER_MEDIA_TYPE);
        if wasm.next().is_none() {
            return Err(OciError::UnsupportedMediaType(
                "image has no application/wasm layer".into(),
            ));
        }
        if manifest.layers.len() != 1 || wasm.next().is_some() {
            return Err(OciError::UnsupportedMediaType(
                "a component image must have exactly one layer".into(),
            ));
        }
        let mut layers = pull_layers(&mut transport, &manifest, limits).await?;
        let layer = layers
            .pop()
            .ok_or_else(|| OciError::Layout("component layer missing after pull".into()))?;
        Ok((layer.data, digest))
    }
}
