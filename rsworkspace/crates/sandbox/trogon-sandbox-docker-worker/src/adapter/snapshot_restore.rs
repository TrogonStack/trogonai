use super::*;

/// Image ref a snapshot digest is restored to locally, matching the tag
/// `DockerWorkerProvider::restore_snapshot_image` imports under. Recomputing
/// it here (rather than only inside that method) lets the warm-pool reset
/// path label a reused container's [`WarmContainer::image_ref`] without an
/// extra OCI pull for a digest it already knows is resident.
pub(super) fn restored_image_tag(digest: &Digest) -> String {
    format!("trogon-sandbox-restore:restored-{}", digest.as_str().replace(':', "-"))
}

pub(super) enum ResolvedSnapshot {
    Rootfs(String),
    Checkpoint(crate::snapshot::PulledSnapshotLayer),
}

impl DockerWorkerProvider {
    pub(super) async fn resolve_snapshot(&self, reference: &OciArtifactRef) -> anyhow::Result<ResolvedSnapshot> {
        verify_if_configured(self.cosign_verifier.as_ref(), reference)
            .await
            .map_err(trogon_sandbox_cosign::into_pull_error)?;
        if let Some(id) = self.digest_cache.imported_image(&reference.digest) {
            // Recheck access to the requested registry and repository on every lease.
            self.oci_client.head_manifest(reference).await?;
            match self.docker.inspect_image(&id).await {
                Ok(_) => {
                    self.digest_cache.touch(reference.digest.clone());
                    return Ok(ResolvedSnapshot::Rootfs(id));
                }
                Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. }) => {}
                Err(error) => return Err(error.into()),
            }
        }

        let layer = pull_snapshot_layer(&self.oci_client, reference).await?;
        if layer_is_checkpoint(&layer.annotations) {
            return Ok(ResolvedSnapshot::Checkpoint(layer));
        }
        let raw = gunzip_tar(&layer.data)?;
        let imported = self
            .inner
            .import_rootfs_image(&raw, &restored_image_tag(&reference.digest))
            .await?;
        let id = self
            .docker
            .inspect_image(&imported)
            .await?
            .id
            .context("imported rootfs has no Docker image ID")?;
        self.digest_cache.record_import(reference.digest.clone(), id.clone());
        Ok(ResolvedSnapshot::Rootfs(id))
    }

    pub(super) async fn restore_snapshot_image(&self, reference: &OciArtifactRef) -> anyhow::Result<String> {
        match self.resolve_snapshot(reference).await? {
            ResolvedSnapshot::Rootfs(id) => Ok(id),
            ResolvedSnapshot::Checkpoint(_) => {
                anyhow::bail!("checkpoint artifact requires SandboxImage::Snapshot.parent and live restore path")
            }
        }
    }

    pub(super) async fn restore_live_checkpoint(
        &self,
        pulled: crate::snapshot::PulledSnapshotLayer,
        reference: &OciArtifactRef,
        parent: Option<&OciImageRef>,
        req: &LeaseRequest,
        lease_id: &LeaseId,
        assignment: Option<&trogon_sandbox_contract::LeaseAttemptIdentity>,
    ) -> anyhow::Result<ProviderLease> {
        self.require_live_checkpoint()?;
        let checkpoint_name = checkpoint_name_from_annotations(&pulled.annotations)
            .ok_or_else(|| anyhow::anyhow!("checkpoint artifact missing trogon.docker.checkpoint.name annotation"))?;
        let parent = parent.ok_or_else(|| {
            anyhow::anyhow!("live checkpoint restore requires SandboxImage::Snapshot.parent base image ref")
        })?;

        let extract_dir = crate::checkpoint::checkpoint_scratch_dir()?;
        untar_checkpoint(&pulled.data, extract_dir.path())?;

        let cpu = lease_cpus(&req.spec);
        let runtime_mount = self.prepare_runtime_mount(&parent.allowlist_string()).await?;
        let run_spec = ContainerRunSpec {
            name: format!("restored-chk-{}", crate::fresh_id::fresh_id()),
            image: parent.allowlist_string(),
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
            labels: self.inner.owner_labels("restored", Some(lease_id.as_str())),
        };

        let container_id = self
            .inner
            .restore_from_checkpoint(
                run_spec,
                &checkpoint_name,
                extract_dir.path().to_string_lossy().as_ref(),
            )
            .await
            .context("restore docker checkpoint")?;

        self.digest_cache.touch(reference.digest.clone());
        let registration_id = crate::fresh_id::fresh_id();
        self.active.lock().await.insert(
            lease_id.as_str().to_owned(),
            ActiveDockerLease {
                runtime_mount: runtime_mount.clone(),
                registration_id: registration_id.clone(),
                dispatch_target: None,
                dispatch_target_bound: false,
                container_id: container_id.clone(),
                snapshot_digest: Some(reference.digest.clone()),
                snapshot_reference: Some(reference.clone()),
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
            self.inner.owner_labels("restored", Some(lease_id.as_str())),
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
        Ok(receipt)
    }
}
