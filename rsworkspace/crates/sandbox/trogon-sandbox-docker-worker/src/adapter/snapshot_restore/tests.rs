//! A snapshot layer is downloaded once per lease, and not at all for a digest the cache already holds.

use std::error::Error;
use std::sync::atomic::{AtomicUsize, Ordering};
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
    InspectStatus, LocalDockerProvider,
};

use super::super::deadline_tests::refused;
use super::super::{DockerWorkerProvider, build_oci_client, default_warm_pool_config};
use super::restored_image_tag;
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

/// An engine that only imports root filesystems, and records how many it imported.
#[derive(Default)]
struct ImportingEngine {
    imported: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl DockerEngine for ImportingEngine {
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
        self.imported
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(image.clone());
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
    async fn lease_image(&self) -> Result<String, Box<dyn Error>> {
        let request = self.request()?;
        let lease = LeaseId::new("snapshot-restore");
        let SandboxImage::Snapshot { reference, parent } = request.spec.image() else {
            return Err("the request names no snapshot".into());
        };
        let live = self
            .provider
            .try_restore_live_checkpoint(reference, parent.as_ref(), &request, &lease, None)
            .await?;
        assert!(live.is_none(), "a rootfs snapshot is not a live checkpoint");
        let (prepared, _) = self.provider.prepare_lease_request(&request, &lease).await?;
        match prepared.spec.image() {
            SandboxImage::Registry { reference, .. } => Ok(reference.to_string()),
            other => Err(format!("the prepared lease still names {other:?}").into()),
        }
    }

    fn layer_pulls(&self) -> usize {
        self.registry.requests.layers.load(Ordering::SeqCst)
    }

    fn imports(&self) -> usize {
        self.engine
            .imported
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

#[tokio::test]
async fn a_lease_for_a_new_snapshot_pulls_its_layer_once() -> TestResult {
    let rig = Rig::start().await?;

    let image = rig.lease_image().await?;

    assert_eq!(rig.layer_pulls(), 1, "the lease downloaded the layer more than once");
    assert_eq!(rig.imports(), 1);
    assert!(
        image.ends_with(&restored_image_tag(&rig.reference.digest)),
        "the lease starts from {image}"
    );
    Ok(())
}

#[tokio::test]
async fn a_lease_for_a_cached_digest_downloads_no_layer() -> TestResult {
    let rig = Rig::start().await?;
    rig.lease_image().await?;
    let pulls = rig.layer_pulls();

    let image = rig.lease_image().await?;

    assert_eq!(rig.layer_pulls(), pulls, "a cached digest was downloaded again");
    assert_eq!(rig.imports(), 1, "a cached digest was imported again");
    assert!(
        rig.registry.requests.manifests.load(Ordering::SeqCst) > 0,
        "the manifest is still read to tell a checkpoint from a rootfs"
    );
    assert!(
        image.ends_with(&restored_image_tag(&rig.reference.digest)),
        "the lease starts from {image}"
    );
    Ok(())
}
