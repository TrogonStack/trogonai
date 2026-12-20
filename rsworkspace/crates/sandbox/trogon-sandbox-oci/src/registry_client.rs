use std::time::Duration;

use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt, stream};
use oci_client::Reference;
use oci_client::client::{Client, ClientConfig, ClientProtocol, Config, DEFAULT_MAX_CONCURRENT_UPLOAD, ImageLayer};
use oci_client::errors::OciDistributionError;
use oci_client::manifest::OciImageManifest;
use oci_client::secrets::RegistryAuth;
use tokio::sync::watch;

use crate::OciError;
use crate::constants::UPLOAD_PIECE_BYTES;

/// The `oci-client` handles for one set of registries, failing a request that makes no progress for `idle`.
///
/// `oci-client` can only bound an upload as a whole: its read timeout starts when a request is sent and runs until the
/// response headers, however steadily the body moves. Layers therefore go through `uploads`, which has no read timeout,
/// as one streamed PUT whose deadline restarts each time the connection takes more of the body.
#[derive(Clone)]
pub struct RegistryClient {
    requests: Client,
    uploads: Client,
    idle: Duration,
}

impl RegistryClient {
    pub fn new(protocol: ClientProtocol, idle: Duration) -> Self {
        let requests = Client::new(ClientConfig {
            protocol: protocol.clone(),
            read_timeout: Some(idle),
            ..Default::default()
        });
        let mut uploads = Client::new(ClientConfig {
            protocol,
            use_monolithic_push: true,
            ..Default::default()
        });
        uploads.tokens = requests.tokens.clone();
        Self {
            requests,
            uploads,
            idle,
        }
    }

    /// The handle for everything but layer uploads.
    pub fn requests(&self) -> &Client {
        &self.requests
    }

    /// Uploads `layers` and `config`, then puts `manifest` at `reference`.
    pub async fn push(
        &self,
        reference: &Reference,
        layers: &[ImageLayer],
        config: Config,
        auth: &RegistryAuth,
        manifest: OciImageManifest,
    ) -> Result<(), OciError> {
        self.uploads
            .store_auth_if_needed(reference.resolve_registry(), auth)
            .await;
        // A manifest that describes exactly these layers already carries their digests.
        let digests: Vec<String> = if manifest.layers.len() == layers.len() {
            manifest.layers.iter().map(|layer| layer.digest.clone()).collect()
        } else {
            layers.iter().map(ImageLayer::sha256_digest).collect()
        };
        stream::iter(layers.iter().zip(digests))
            .map(|(layer, digest)| async move { self.upload(reference, layer.data.clone(), &digest).await })
            .boxed()
            .buffer_unordered(DEFAULT_MAX_CONCURRENT_UPLOAD)
            .try_collect::<()>()
            .await?;
        self.requests.push(reference, &[], config, auth, Some(manifest)).await?;
        Ok(())
    }

    /// Uploads one blob, giving up once the connection takes none of it for the idle deadline. The requests before the
    /// body, and the registry's answer after it, each get one such period.
    async fn upload(&self, reference: &Reference, blob: Bytes, digest: &str) -> Result<(), OciError> {
        let size = blob.len() as u64;
        let (taken, mut progress) = watch::channel(());
        let pieces = stream::unfold(blob, |mut rest| async move {
            let piece = rest.split_to(rest.len().min(UPLOAD_PIECE_BYTES));
            (!piece.is_empty()).then_some((Ok::<_, OciDistributionError>(piece), rest))
        })
        .inspect(move |_| {
            taken.send_replace(());
        });

        let stalled = async {
            while let Ok(Ok(())) = tokio::time::timeout(self.idle, progress.changed()).await {}
            // The sender goes away with the body, which leaves the registry's answer to wait for.
            if progress.has_changed().is_err() {
                tokio::time::sleep(self.idle).await;
            }
        };
        tokio::select! {
            uploaded = self.uploads.push_blob_stream(reference, pieces, digest, Some(size)) => {
                uploaded?;
                Ok(())
            }
            () = stalled => Err(OciError::Unreachable(format!(
                "the upload of blob {digest} ({size} bytes) made no progress for {:?}",
                self.idle
            ))),
        }
    }
}
