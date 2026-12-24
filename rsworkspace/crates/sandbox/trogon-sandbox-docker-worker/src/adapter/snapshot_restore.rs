use super::*;
use crate::checkpoint::format::CheckpointFormat;

/// Image ref a snapshot digest is restored to locally, matching the tag
/// `DockerWorkerProvider::restore_snapshot_image` imports under. Recomputing
/// it here (rather than only inside that method) lets the warm-pool reset
/// path label a reused container's [`WarmContainer::image_ref`] without an
/// extra OCI pull for a digest this worker restored. The tag is mutable -- a
/// host prune can remove it -- so a lease launches on the daemon's immutable
/// image identity, which `restore_snapshot_image` returns; this tag only
/// names the import.
pub(super) fn restored_image_tag(digest: &Digest) -> String {
    format!("trogon-sandbox-restore:restored-{}", digest.as_str().replace(':', "-"))
}

pub(super) enum LiveCheckpointRestore {
    Restored(ProviderLease),
    NotCheckpoint(SnapshotLayerManifest),
}

impl DockerWorkerProvider {
    pub(super) async fn restore_snapshot_image(
        &self,
        reference: &OciArtifactRef,
        manifest: Option<SnapshotLayerManifest>,
    ) -> anyhow::Result<String> {
        verify_if_configured(self.cosign_verifier.as_ref(), reference)
            .await
            .map_err(trogon_sandbox_cosign::into_pull_error)?;
        // The manifest says whether this is a checkpoint and the digest cache says whether the
        // image is already imported; the layer is downloaded only for a digest that is neither.
        let manifest = match manifest {
            Some(manifest) => manifest,
            None => read_snapshot_manifest(&self.oci_client, reference).await?,
        };
        if manifest.target() != reference {
            anyhow::bail!("snapshot manifest belongs to another reference");
        }
        if layer_is_checkpoint(manifest.annotations()) {
            anyhow::bail!("checkpoint artifact requires SandboxImage::Snapshot.parent and live restore path");
        }

        // The launch is pinned to the daemon's immutable identity of the imported image,
        // never to the tag: [`BollardEngine::ensure_image`] answers a missing content
        // identity by failing (`DockerError::LocalImageAbsent`) rather than by sending it
        // to a registry, so a host prune between this check and the launch's pull decision
        // can never turn a restored snapshot into a registry pull (#3651).
        let tag = restored_image_tag(&reference.digest);
        if self.digest_cache.contains(&reference.digest) {
            // A cache hit says this worker imported the layer once, not that the daemon
            // still has it: a host-side image prune can remove the image while the cache
            // entry lives. The tag is local-only (no registry serves the
            // `trogon-sandbox-restore` repository), so identity is resolved without a
            // registry fallback and a gone image is imported from its layer again instead
            // of handing the launch a tag `ensure_image` would try to pull.
            //
            // The tag names the artifact digest, so an image under it is the one this
            // worker imported for that digest: two imports of the same layer hold the same
            // content, whichever wins the daemon's rename race (`DockerEngine::import_rootfs`
            // resolves it). An engine that cannot answer fails the lease here rather than
            // downloading a layer the daemon may already have, and the cache entry is kept:
            // a later lease retries the import once the engine answers again.
            match self.inner.engine().image_identity(&tag).await {
                Ok(Some(identity)) => {
                    info!(digest = %reference.digest, image = %identity, "snapshot digest cache hit");
                    self.digest_cache.touch(reference.digest.clone());
                    return Ok(identity);
                }
                Ok(None) => {
                    warn!(
                        digest = %reference.digest,
                        image = %tag,
                        "cached snapshot image is gone on the daemon; importing its layer again"
                    );
                }
                Err(error) => {
                    return Err(
                        anyhow::Error::new(error).context("check the cached snapshot image before reusing its tag")
                    );
                }
            }
        }

        let pulled = manifest.pull_layer(&self.oci_client).await?;
        let raw_tar = gunzip_tar(&pulled.data)?;
        self.inner.import_rootfs_image(&raw_tar, &tag).await?;
        let identity = self
            .inner
            .engine()
            .image_identity(&tag)
            .await
            .map_err(anyhow::Error::new)
            .with_context(|| format!("resolve the identity of the imported snapshot image {tag}"))?
            .ok_or_else(|| anyhow::anyhow!("the imported snapshot image {tag} is not on the daemon"))?;
        self.digest_cache.touch(reference.digest.clone());
        Ok(identity)
    }

    pub(super) async fn try_restore_live_checkpoint(
        &self,
        reference: &OciArtifactRef,
        parent: Option<&OciImageRef>,
        req: &LeaseRequest,
        lease_id: &LeaseId,
        assignment: Option<&trogon_sandbox_contract::LeaseAttemptIdentity>,
    ) -> anyhow::Result<LiveCheckpointRestore> {
        // Only a checkpoint downloads its layer here. A rootfs snapshot is left to
        // `restore_snapshot_image`, which downloads its layer at most once per digest
        // while the imported image stays on the daemon, and again only when a cache hit
        // finds that image gone.
        let manifest = read_snapshot_manifest(&self.oci_client, reference).await?;
        if !layer_is_checkpoint(manifest.annotations()) {
            return Ok(LiveCheckpointRestore::NotCheckpoint(manifest));
        }

        self.require_live_checkpoint()?;
        verify_if_configured(self.cosign_verifier.as_ref(), reference)
            .await
            .map_err(trogon_sandbox_cosign::into_pull_error)?;
        let pulled = manifest.pull_layer(&self.oci_client).await?;
        let checkpoint_name = checkpoint_name_from_annotations(&pulled.annotations)
            .ok_or_else(|| anyhow::anyhow!("checkpoint artifact missing trogon.docker.checkpoint.name annotation"))?;
        let parent = parent.ok_or_else(|| {
            anyhow::anyhow!("live checkpoint restore requires SandboxImage::Snapshot.parent base image ref")
        })?;

        let extract_dir = crate::checkpoint::checkpoint_scratch_dir()?;
        let keys = Arc::clone(&self.checkpoint_keys);
        let annotations = pulled.annotations.clone();
        let archive = tokio::task::spawn_blocking(move || keys.open(pulled.data, &annotations))
            .await?
            .context("open checkpoint archive")?;
        untar_checkpoint(&archive, extract_dir.path())?;

        let parent_ref = parent.allowlist_string();
        let format = CheckpointFormat::read(&pulled.annotations)?;
        let load = self.checkpoint_images.acquire(&reference.digest);
        let (image, process_dir) = if format == CheckpointFormat::WritableLayer {
            let image = crate::checkpoint::filesystem::restore(
                &self.docker,
                extract_dir.path(),
                &parent_ref,
                &self.checkpoint_images,
                &load,
            )
            .await?;
            (image, extract_dir.path().join(crate::checkpoint::PROCESS_DIR))
        } else {
            (parent_ref.clone(), extract_dir.path().to_owned())
        };
        let cpu = lease_cpus(&req.spec);
        let runtime_mount = self.prepare_runtime_mount(&parent_ref).await?;
        let labels = self.inner.owner_labels(
            "restored",
            Some(lease_id.as_str()),
            assignment.map(|identity| identity.target.attempt_id.as_str()),
        );
        let run_spec = ContainerRunSpec {
            name: format!("restored-chk-{}", crate::fresh_id::fresh_id()),
            image,
            memory_mib: req.spec.memory_mib().get(),
            cpu,
            env: vec![],
            binds: runtime_mount
                .as_ref()
                .map(|mount| vec![mount.binding()])
                .unwrap_or_default(),
            network_mode: "none".to_string(),
            entrypoint_override: None,
            cmd_override: None,
            working_dir: None,
            user: self.inner.default_user().map(String::from),
            cap_add: self.inner.hardening().capability_sets(&[]).0,
            cap_drop: self.inner.hardening().capability_sets(&[]).1,
            exposed_ports: vec![],
            hardening: self.inner.hardening().clone(),
            disk_mib: req.spec.disk_mib(),
            labels: labels.clone(),
        };

        let restored = self
            .inner
            .restore_from_checkpoint(run_spec, &checkpoint_name, process_dir.to_string_lossy().as_ref())
            .await
            .context("restore docker checkpoint");
        // The lease keeps the rebuilt image until its container is torn down.
        // Releasing it on failure lets Docker delete the image, or keeps its
        // tag visible if a failed restore left a container behind.
        let container_id = restored?;
        let checkpoint_image = load.get().is_some_and(|image| image.tag.is_some()).then_some(load);

        self.digest_cache.touch(reference.digest.clone());
        let registration_id = crate::fresh_id::fresh_id();
        self.active.lock().await.insert(
            lease_id.as_str().to_owned(),
            ActiveDockerLease {
                runtime_mount: runtime_mount.clone(),
                registration_id: registration_id.clone(),
                dispatch_target: assignment.map(|identity| identity.target.clone()),
                dispatch_target_bound: false,
                container_id: container_id.clone(),
                snapshot_digest: Some(reference.digest.clone()),
                snapshot_reference: Some(reference.clone()),
                checkpoint_image,
                memory_mib: req.spec.memory_mib().get(),
                cpu,
                policy_file_path: None,
                sidecar_id: None,
                exposed_port_endpoints: HashMap::new(),
                request: Box::new(req.clone()),
                // Restores the checkpointed process as PID 1, not `sleep
                // infinity`; the reset script's "kill everything but PID 1"
                // would leave that workload running for the next tenant.
                warm_pool_eligible: false,
            },
        );

        self.remember_created_native(
            lease_id,
            &registration_id,
            &container_id,
            labels,
            req.spec.memory_mib().get(),
            cpu,
            Some(reference.digest.clone()),
        )
        .await?;
        let receipt = self
            .retain_allocated_assignment(lease_id, &container_id, assignment)
            .await?;
        self.pin_created_native(lease_id, &registration_id, &container_id)
            .await?;

        if let (Some(runtime), Some(mount)) = (&self.command_runtime, &runtime_mount)
            && let Err(error) = runtime.verify_mount(&self.docker, &container_id, mount).await
        {
            self.cancel_locked(lease_id)
                .await
                .context("retire a restored container with unverified runtime provenance")?;
            return Err(error);
        }

        self.rollback_state.remember(lease_id, req).await;
        self.record_start_baseline(lease_id, &container_id).await;
        Ok(LiveCheckpointRestore::Restored(receipt))
    }
}

#[cfg(test)]
mod tests;
