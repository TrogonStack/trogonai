//! A snapshot layer is downloaded once per digest while its imported image stays on the
//! daemon, and again when a cache hit finds that image gone.

use std::collections::HashSet;
use std::error::Error;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use async_nats::jetstream;
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{
    ArtifactType, Digest, LeaseId, LeaseRequest, OciArtifactRef, OciImageRef, SandboxImage, SandboxSpec,
};
use trogon_sandbox_oci::RegistryHost;
use trogon_sandbox_providers::{
    CheckpointCreateSpec, CheckpointRestoreSpec, ContainerRunSpec, ContainerStartResult, DockerEngine, DockerError,
    InspectStatus, LocalDockerProvider, is_content_identity,
};

use super::super::deadline_tests::refused;
use super::super::{DockerWorkerProvider, build_oci_client, default_warm_pool_config};
use super::{LiveCheckpointRestore, restored_image_tag};
use crate::digest_cache::DigestCache;
use crate::snapshot::{ROOTFS_LAYER_MEDIA_TYPE, gzip_tar};
use crate::support_tests::{TestResult, lease_request_with, spec_parts};

fn sha256(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

#[derive(Default)]
struct Requests {
    manifests: AtomicUsize,
    layers: AtomicUsize,
}

/// A registry that serves one artifact over plain HTTP and counts the manifest and layer reads it answers.
struct CountingRegistry {
    address: String,
    requests: Arc<Requests>,
    task: JoinHandle<()>,
}

impl Drop for CountingRegistry {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl CountingRegistry {
    async fn start(manifest: Vec<u8>, layer: Vec<u8>) -> Result<Self, Box<dyn Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?.to_string();
        let requests = Arc::new(Requests::default());
        let served = Arc::new((manifest, layer));
        let counted = Arc::clone(&requests);
        let task = tokio::spawn(async move {
            let mut connections = tokio::task::JoinSet::new();
            while let Ok((stream, _)) = listener.accept().await {
                connections.spawn(serve(stream, Arc::clone(&served), Arc::clone(&counted)));
            }
        });
        Ok(Self {
            address,
            requests,
            task,
        })
    }
}

async fn serve(mut stream: tokio::net::TcpStream, served: Arc<(Vec<u8>, Vec<u8>)>, requests: Arc<Requests>) {
    let (manifest, layer) = &*served;
    let mut buffered = Vec::new();
    let mut chunk = [0; 4096];
    while let Ok(read @ 1..) = stream.read(&mut chunk).await {
        buffered.extend_from_slice(chunk.get(..read).unwrap_or_default());
        while let Some(end) = buffered.windows(4).position(|window| window == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(buffered.get(..end).unwrap_or_default()).into_owned();
            buffered.drain(..end + 4);
            let mut words = head.split_whitespace();
            let (method, path) = (words.next().unwrap_or_default(), words.next().unwrap_or_default());
            let (status, content_type, digest, body): (&str, &str, Option<String>, &[u8]) = if path == "/v2/" {
                ("200 OK", "application/json", None, b"{}")
            } else if path.contains("/manifests/") {
                if method == "GET" {
                    requests.manifests.fetch_add(1, Ordering::SeqCst);
                }
                (
                    "200 OK",
                    "application/vnd.oci.image.manifest.v1+json",
                    Some(sha256(manifest)),
                    manifest,
                )
            } else if path.contains("/blobs/") && path.ends_with(&sha256(layer)) {
                if method == "GET" {
                    requests.layers.fetch_add(1, Ordering::SeqCst);
                }
                ("200 OK", "application/octet-stream", None, layer)
            } else if path.contains("/blobs/") {
                ("200 OK", "application/octet-stream", None, b"{}")
            } else {
                ("404 Not Found", "application/json", None, b"{}")
            };
            let mut reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
                body.len()
            );
            if let Some(digest) = digest {
                reply.push_str(&format!("Docker-Content-Digest: {digest}\r\n"));
            }
            reply.push_str("\r\n");
            let body = if method == "HEAD" { &[][..] } else { body };
            if stream.write_all(reply.as_bytes()).await.is_err() || stream.write_all(body).await.is_err() {
                return;
            }
        }
    }
}

/// An engine that imports root filesystems and models the daemon's image store: an
/// imported tag resolves to a deterministic immutable identity, and `ensure_image` pulls
/// a missing named reference but refuses a missing content identity without any pull.
#[derive(Default)]
struct ImportingEngine {
    imported: Mutex<Vec<String>>,
    present: Mutex<HashSet<String>>,
    pull_attempts: AtomicUsize,
    presence_error: AtomicBool,
    vanish_after_identity_check: AtomicBool,
}

impl ImportingEngine {
    fn locked_imported(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.imported.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn locked_present(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.present.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The immutable identity the daemon reports for an imported tag.
    fn identity_of(tag: &str) -> String {
        sha256(tag.as_bytes())
    }

    /// Simulates a host-side prune that removes the imported image while the digest cache lives.
    fn remove_image(&self, image: &str) {
        let mut present = self.locked_present();
        present.remove(image);
        present.remove(&Self::identity_of(image));
    }

    fn fail_presence_check(&self) {
        self.presence_error.store(true, Ordering::SeqCst);
    }

    /// Simulates a prune landing after an identity check passed but before the launch
    /// asks the engine to ensure the image.
    fn vanish_after_next_identity_check(&self) {
        self.vanish_after_identity_check.store(true, Ordering::SeqCst);
    }
}

#[async_trait::async_trait]
impl DockerEngine for ImportingEngine {
    async fn ensure_image(&self, image: &str) -> Result<(), DockerError> {
        if self.image_identity(image).await?.is_some() {
            return Ok(());
        }
        if is_content_identity(image) {
            return Err(DockerError::LocalImageAbsent {
                image: image.to_owned(),
            });
        }
        self.pull_attempts.fetch_add(1, Ordering::SeqCst);
        // What the daemon answers for a local-only tag no registry serves.
        Err(refused("create_image pull"))
    }
    async fn image_identity(&self, image: &str) -> Result<Option<String>, DockerError> {
        if self.presence_error.load(Ordering::SeqCst) {
            return Err(refused("inspect_image"));
        }
        let identity = {
            let present = self.locked_present();
            if !present.contains(image) {
                return Ok(None);
            }
            if is_content_identity(image) {
                image.to_owned()
            } else {
                Self::identity_of(image)
            }
        };
        if self.vanish_after_identity_check.swap(false, Ordering::SeqCst) {
            self.locked_present().clear();
        }
        Ok(Some(identity))
    }
    async fn create_and_start(&self, _: ContainerRunSpec) -> Result<ContainerStartResult, DockerError> {
        Err(refused("allocation"))
    }
    async fn inspect(&self, _: &str) -> Result<InspectStatus, DockerError> {
        Err(refused("container"))
    }
    async fn kill(&self, _: &str) -> Result<(), DockerError> {
        Err(refused("kill"))
    }
    async fn commit(&self, _: &str, _: &str, _: &str) -> Result<String, DockerError> {
        Err(refused("commit"))
    }
    async fn export_rootfs(&self, _: &str) -> Result<Vec<u8>, DockerError> {
        Err(refused("export"))
    }
    async fn import_rootfs(&self, _: &[u8], repo: &str, tag: &str) -> Result<String, DockerError> {
        let image = format!("{repo}:{tag}");
        self.locked_imported().push(image.clone());
        let mut present = self.locked_present();
        present.insert(Self::identity_of(&image));
        present.insert(image.clone());
        Ok(image)
    }
    async fn create_checkpoint_leave_running(&self, _: &str, _: &CheckpointCreateSpec) -> Result<(), DockerError> {
        Err(refused("checkpoint"))
    }
    async fn start_from_checkpoint(&self, _: &str, _: &CheckpointRestoreSpec) -> Result<(), DockerError> {
        Err(refused("restore"))
    }
    async fn create_container_stopped(&self, _: ContainerRunSpec) -> Result<String, DockerError> {
        Err(refused("create"))
    }
    async fn list_by_labels(&self, _: &[(&str, &str)]) -> Result<Vec<String>, DockerError> {
        Err(refused("list"))
    }
    async fn remove(&self, _: &str) -> Result<(), DockerError> {
        Err(refused("remove"))
    }
}

struct Rig {
    _server: JetStreamTestServer,
    registry: CountingRegistry,
    engine: Arc<ImportingEngine>,
    provider: DockerWorkerProvider,
    reference: OciArtifactRef,
}

impl Rig {
    async fn start() -> Result<Self, Box<dyn Error>> {
        let layer = gzip_tar(b"not a real tar: the engine here only counts imports")?;
        let manifest = serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "artifactType": ArtifactType::SandboxRootfsV1.media_type(),
            "config": {"mediaType": "application/vnd.oci.empty.v1+json", "digest": sha256(b"{}"), "size": 2},
            "layers": [{"mediaType": ROOTFS_LAYER_MEDIA_TYPE, "digest": sha256(&layer), "size": layer.len()}],
        }))?;
        let reference_digest = Digest::new(sha256(&manifest))?;
        let registry = CountingRegistry::start(manifest, layer).await?;
        let reference = OciArtifactRef {
            registry: registry.address.clone(),
            repository: "snapshots/one".to_owned(),
            digest: reference_digest,
            artifact_type: ArtifactType::SandboxRootfsV1,
        };
        let engine = Arc::new(ImportingEngine::default());
        let server = JetStreamTestServer::start().await;
        let provider = DockerWorkerProvider::new(
            LocalDockerProvider::new(Arc::clone(&engine) as Arc<dyn DockerEngine>, "unused".into()),
            "unused".into(),
            jetstream::new(server.client().await),
            "unused".into(),
            "snapshot-restore".into(),
            build_oci_client(vec![RegistryHost::new(registry.address.clone())?])?,
            "docker.io".into(),
            None,
            Arc::new(DigestCache::new(8)),
            None,
            None,
            default_warm_pool_config(),
        )?;
        Ok(Self {
            _server: server,
            registry,
            engine,
            provider,
            reference,
        })
    }

    fn request(&self) -> Result<LeaseRequest, Box<dyn Error>> {
        let mut parts = spec_parts()?;
        parts.image = SandboxImage::Snapshot {
            reference: self.reference.clone(),
            parent: None::<OciImageRef>,
        };
        lease_request_with("snapshot-restore", SandboxSpec::new(parts)?)
    }

    /// What `lease_locked_with_assignment` does with a snapshot image before it starts a container.
    async fn lease_image(&self) -> anyhow::Result<String> {
        let request = self.request().map_err(|error| anyhow::anyhow!("{error}"))?;
        let lease = LeaseId::new("snapshot-restore");
        let SandboxImage::Snapshot { reference, parent } = request.spec.image() else {
            anyhow::bail!("the request names no snapshot");
        };
        let manifest = match self
            .provider
            .try_restore_live_checkpoint(reference, parent.as_ref(), &request, &lease, None)
            .await?
        {
            LiveCheckpointRestore::Restored(_) => anyhow::bail!("a rootfs snapshot is not a live checkpoint"),
            LiveCheckpointRestore::NotCheckpoint(manifest) => manifest,
        };
        let (prepared, _) = self
            .provider
            .prepare_lease_request(&request, &lease, Some(manifest))
            .await?;
        let image = match prepared.spec.image() {
            SandboxImage::Registry { reference, .. } => reference.to_string(),
            other => anyhow::bail!("the prepared lease still names {other:?}"),
        };
        // What `LocalDockerProvider::launch` does before creating a container: the image is
        // pinned by its immutable identity, which a missing image fails instead of pulling.
        self.provider.inner.engine().ensure_image(&image).await?;
        Ok(image)
    }

    fn layer_pulls(&self) -> usize {
        self.registry.requests.layers.load(Ordering::SeqCst)
    }

    fn manifest_reads(&self) -> usize {
        self.registry.requests.manifests.load(Ordering::SeqCst)
    }

    fn imports(&self) -> usize {
        self.engine.locked_imported().len()
    }

    fn pull_attempts(&self) -> usize {
        self.engine.pull_attempts.load(Ordering::SeqCst)
    }

    fn identity(&self) -> String {
        ImportingEngine::identity_of(&restored_image_tag(&self.reference.digest))
    }
}

#[tokio::test]
async fn a_lease_for_a_new_snapshot_pulls_its_layer_once() -> TestResult {
    let rig = Rig::start().await?;

    let image = rig.lease_image().await?;

    assert_eq!(rig.layer_pulls(), 1, "the lease downloaded the layer more than once");
    assert_eq!(rig.manifest_reads(), 1, "the lease read the manifest more than once");
    assert_eq!(rig.imports(), 1);
    assert_eq!(
        image,
        rig.identity(),
        "the lease starts from the daemon's immutable identity"
    );
    assert_eq!(rig.pull_attempts(), 0, "a restored snapshot must never be pulled");
    Ok(())
}

#[tokio::test]
async fn a_lease_for_a_cached_digest_downloads_no_layer() -> TestResult {
    let rig = Rig::start().await?;
    rig.lease_image().await?;
    assert_eq!(
        rig.manifest_reads(),
        1,
        "the first lease read the manifest more than once"
    );
    let pulls = rig.layer_pulls();
    let reads = rig.manifest_reads();

    let image = rig.lease_image().await?;

    assert_eq!(rig.layer_pulls(), pulls, "a cached digest was downloaded again");
    assert_eq!(rig.imports(), 1, "a cached digest was imported again");
    assert_eq!(
        rig.manifest_reads() - reads,
        1,
        "a cached lease must read the manifest once to tell a checkpoint from a rootfs"
    );
    assert_eq!(
        image,
        rig.identity(),
        "the lease starts from the daemon's immutable identity"
    );
    assert_eq!(rig.pull_attempts(), 0, "a restored snapshot must never be pulled");
    Ok(())
}

#[tokio::test]
async fn a_cached_digest_whose_image_was_removed_is_imported_again() -> TestResult {
    let rig = Rig::start().await?;
    let first = rig.lease_image().await?;
    let tag = restored_image_tag(&rig.reference.digest);
    assert_eq!(rig.layer_pulls(), 1);
    assert_eq!(rig.imports(), 1);

    // A host-side image prune removes the tag while this worker's digest cache still holds the digest.
    rig.engine.remove_image(&tag);
    assert!(
        rig.engine.image_identity(&tag).await?.is_none(),
        "the fixture removed the image"
    );

    let second = rig.lease_image().await?;

    assert_eq!(
        rig.layer_pulls(),
        2,
        "a cached digest whose image is gone was not downloaded again"
    );
    assert_eq!(
        rig.imports(),
        2,
        "a cached digest whose image is gone was not imported again"
    );
    assert_eq!(second, first, "the lease must start from the restored image's identity");
    assert_eq!(rig.pull_attempts(), 0, "a restored snapshot must never be pulled");
    Ok(())
}

#[tokio::test]
async fn a_cached_digest_whose_image_check_fails_is_not_reimported() -> TestResult {
    let rig = Rig::start().await?;
    rig.lease_image().await?;
    let pulls = rig.layer_pulls();

    rig.engine.fail_presence_check();
    let error = rig
        .lease_image()
        .await
        .err()
        .ok_or("a failed image check must fail the lease")?;
    let rendered = format!("{error:#}");

    assert!(
        rendered.contains("inspect_image failed"),
        "the engine failure must surface instead of a reimport: {rendered}"
    );
    assert_eq!(
        rig.layer_pulls(),
        pulls,
        "an engine error must not trigger a layer download"
    );
    assert_eq!(rig.imports(), 1);
    Ok(())
}

#[tokio::test]
async fn concurrent_leases_that_find_a_cached_image_gone_both_succeed() -> TestResult {
    let rig = Rig::start().await?;
    let tag = restored_image_tag(&rig.reference.digest);
    rig.lease_image().await?;
    rig.engine.remove_image(&tag);

    let (first, second) = tokio::join!(rig.lease_image(), rig.lease_image());

    // Either lease may win the reimport: both may import the missing image, or the
    // faster one may import it before the other's identity check, which then reuses
    // it. The tag is content-addressed, so both interleavings yield the same identity;
    // the contract is that both leases end up with a usable image.
    let identity = rig.identity();
    assert_eq!(
        first?, identity,
        "the first lease must start from the restored image's identity"
    );
    assert_eq!(
        second?, identity,
        "the second lease must start from the restored image's identity"
    );
    assert!(
        (2..=3).contains(&rig.imports()),
        "at least one lease must reimport the missing image and at most both: {}",
        rig.imports()
    );
    assert!(
        rig.engine.image_identity(&tag).await?.is_some(),
        "the tag must be present after the race"
    );
    assert_eq!(rig.pull_attempts(), 0, "a restored snapshot must never be pulled");
    Ok(())
}

/// A prune that lands after the restore's identity check and before the launch's final
/// pull decision must fail safely without any registry pull attempt; the kept digest cache
/// entry then recovers on the next lease.
#[tokio::test]
async fn an_image_removed_between_the_restore_check_and_launch_fails_without_a_pull() -> TestResult {
    let rig = Rig::start().await?;
    rig.lease_image().await?;
    assert_eq!(rig.pull_attempts(), 0);

    rig.engine.vanish_after_next_identity_check();
    let error = rig
        .lease_image()
        .await
        .err()
        .ok_or("a missing image at launch must fail the lease")?;
    let rendered = format!("{error:#}");

    assert!(
        rendered.contains("no registry can serve it"),
        "the launch must refuse a missing content identity instead of pulling: {rendered}"
    );
    assert_eq!(
        rig.pull_attempts(),
        0,
        "a local content identity must never be sent to a registry pull"
    );

    let pulls = rig.layer_pulls();
    let imports = rig.imports();
    let identity = rig.lease_image().await?;

    assert_eq!(rig.layer_pulls(), pulls + 1, "the next lease must reimport the layer");
    assert_eq!(rig.imports(), imports + 1, "the next lease must import the image again");
    assert_eq!(identity, rig.identity());
    assert_eq!(rig.pull_attempts(), 0);
    Ok(())
}
