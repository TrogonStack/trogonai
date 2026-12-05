use super::*;

impl BrokerCore {
    pub(in crate::core) async fn check_existing_guest(
        &self,
        req: &LeaseRequest,
        record: &LeaseRecord,
    ) -> Result<(), Box<LeaseResponse>> {
        let workspace = req.spec.workspace();
        let previous_workspace = record.spec.workspace();
        if (matches!(workspace, WorkspaceSource::HostMount { .. })
            || matches!(previous_workspace, WorkspaceSource::HostMount { .. }))
            && (workspace != previous_workspace || !req.provider_pref.contains(&record.provider))
        {
            return Err(LeaseResponse::Denied(LeaseError::InvalidSpec {
                reason: "existing lease does not match the requested host workspace".into(),
            })
            .into());
        }
        if super::super::lease_delete::is_managed_workspace_lease(record) {
            match self.active_leases.get(&record.lease_id).await {
                Ok(Some(indexed))
                    if !super::super::dispatch_transaction::same_assignment(&indexed, record)
                        || indexed.spec.workspace() != previous_workspace
                        || (!indexed.sandbox_id.is_empty() && indexed.sandbox_id != record.sandbox_id) =>
                {
                    return Err(LeaseResponse::Denied(LeaseError::InvalidSpec {
                        reason: "active workspace lease does not match the original dispatch attempt".into(),
                    })
                    .into());
                }
                Ok(_) => {}
                Err(error) => return Err(LeaseResponse::Denied(backend(error)).into()),
            }
        }
        if record.provider == ProviderKind::DarwinVm
            && let Some(requirements) = req
                .required_capabilities
                .as_ref()
                .filter(|r| r.needs_cpu_time_limit.is_required())
        {
            return Err(LeaseResponse::Denied(LeaseError::NoWorkerSatisfiesCapabilities {
                requirements: Box::new(requirements.clone()),
            })
            .into());
        }
        let previous = record.spec.platform().guest;
        let desired = req.spec.platform().guest;
        let incompatible = || {
            LeaseResponse::Denied(LeaseError::InvalidSpec {
                reason: "existing lease does not satisfy the requested guest platform".into(),
            })
        };
        let Some(requested) = desired else {
            return Ok(());
        };
        let previous = previous.ok_or_else(incompatible)?;
        if previous.os != requested.os
            || previous.architecture != requested.architecture
            || previous.accelerator != requested.accelerator
        {
            return Err(incompatible().into());
        }
        if requested.execution_mode.is_none() || requested.execution_mode == previous.execution_mode {
            return Ok(());
        }
        if previous.execution_mode.is_some() {
            return Err(incompatible().into());
        }
        let worker = record.worker_id.as_ref().ok_or_else(incompatible)?;
        let heartbeat = self
            .worker_registry
            .current_worker(record.provider, worker)
            .await
            .ok_or_else(incompatible)?;
        if heartbeat
            .profile
            .placement
            .guest
            .is_some_and(|runtime| requested.matches(runtime))
        {
            Ok(())
        } else {
            Err(incompatible().into())
        }
    }

    pub(super) async fn preflight_lease_request(
        &self,
        req: &mut LeaseRequest,
        ctx: &mut CreateCtx,
    ) -> Result<
        std::collections::HashMap<trogon_sandbox_contract::DriveId, trogon_sandbox_contract::DriveRecord>,
        Box<LeaseResponse>,
    > {
        if let Err(reason) = validate_spec(req, self.lifetime.max_lease_lifetime_seconds) {
            warn!(reason = %reason, "lease request denied: invalid spec");
            self.metrics
                .record_dispatch(req.tenant.as_str(), ProviderKind::Mock, "denied_invalid_spec");
            return Err(LeaseResponse::Denied(LeaseError::InvalidSpec {
                reason: reason.to_string(),
            })
            .into());
        }

        if let Err(e) = self.lifetime.check(req) {
            warn!(error = ?e, tenant = %req.tenant, "lease request denied: lifetime policy");
            self.metrics
                .record_dispatch(req.tenant.as_str(), ProviderKind::Mock, "denied_lifetime");
            return Err(LeaseResponse::Denied(e).into());
        }

        let request_key = req.idempotency_key.clone();
        match self.idempotency.get_attempt(&req.tenant, &request_key).await {
            Ok(Some(record)) => {
                self.check_existing_guest(req, &record).await?;
                return Err(Box::new(self.attempt_response(record).await));
            }
            Ok(None) => (),
            Err(error) => {
                return Err(LeaseResponse::Denied(LeaseError::Backend {
                    message: format!("dispatch journal lookup failed: {error}"),
                })
                .into());
            }
        }

        let mut drive_records = std::collections::HashMap::new();
        for mount in req.spec.drives() {
            match self.drive_store.get(&mount.drive_id).await {
                Ok(Some(record))
                    if record.tenant != req.tenant || record.id != mount.drive_id || record.id.tenant != req.tenant =>
                {
                    warn!(
                        tenant = %req.tenant,
                        drive = %mount.drive_id.name,
                        "lease request denied: drive belongs to a different tenant"
                    );
                    self.metrics
                        .record_dispatch(req.tenant.as_str(), ProviderKind::Mock, "denied_drive_not_found");
                    return Err(LeaseResponse::Denied(LeaseError::InvalidSpec {
                        reason: DriveError::DriveNotFound {
                            drive_id: mount.drive_id.clone(),
                        }
                        .to_string(),
                    })
                    .into());
                }
                Ok(Some(record)) => {
                    // A re-driven create finds the drive attached to its own lease.
                    if let Some(lease_id) = record.attached_lease.clone()
                        && ctx.preassigned.as_ref().is_none_or(|p| p.lease_id != lease_id)
                    {
                        warn!(
                            tenant = %req.tenant,
                            drive = %mount.drive_id.name,
                            lease_id = %lease_id,
                            "lease request denied: drive already attached to another lease"
                        );
                        self.metrics
                            .record_dispatch(req.tenant.as_str(), ProviderKind::Mock, "denied_drive_attached");
                        return Err(LeaseResponse::Denied(LeaseError::InvalidSpec {
                            reason: DriveError::DriveAttached {
                                drive_id: mount.drive_id.clone(),
                                lease_id,
                            }
                            .to_string(),
                        })
                        .into());
                    }
                    drive_records.insert(mount.drive_id.clone(), record);
                }
                Ok(None) => {
                    warn!(
                        tenant = %req.tenant,
                        drive = %mount.drive_id.name,
                        "lease request denied: drive not found"
                    );
                    self.metrics
                        .record_dispatch(req.tenant.as_str(), ProviderKind::Mock, "denied_drive_not_found");
                    return Err(LeaseResponse::Denied(LeaseError::InvalidSpec {
                        reason: DriveError::DriveNotFound {
                            drive_id: mount.drive_id.clone(),
                        }
                        .to_string(),
                    })
                    .into());
                }
                Err(e) => {
                    warn!(error = %e, "lease request denied: drive store lookup failed");
                    return Err(LeaseResponse::Denied(LeaseError::Backend { message: e.to_string() }).into());
                }
            }
        }

        if let Some(network_policy) = req.spec.network_policy()
            && let Err(reason) = validate_network_policy(network_policy)
        {
            warn!(reason = %reason, "lease request denied: invalid network policy");
            let reason = reason.to_string();
            self.metrics
                .record_dispatch(req.tenant.as_str(), ProviderKind::Mock, "denied_invalid_network_policy");
            return Err(LeaseResponse::Denied(LeaseError::InvalidNetworkPolicy { reason }).into());
        }

        // Named-lease reconnect: if `name` already maps to a still-Running
        // lease, hand that lease back instead of creating a new one. A stale
        // (not-found or not-Running) index entry falls through to normal
        // creation below, where it gets overwritten once the new lease is
        // granted; the snapshot-tag mechanism (not the active-lease store)
        // carries resumability across that gap.
        if let Some(name) = &req.name {
            match self.resolve_named_lease(&req.tenant, name.as_str()).await {
                Ok(Some(existing_lease_id)) => match self.active_leases.get(&existing_lease_id).await {
                    Ok(Some(record)) if record.tenant != req.tenant || record.lease_id != existing_lease_id => {
                        return Err(LeaseResponse::Denied(LeaseError::Backend {
                            message: "named lease index ownership mismatch".into(),
                        })
                        .into());
                    }
                    Ok(Some(record))
                        if record.status == LeaseStatus::Running
                            && record.tenant == req.tenant
                            && record.lease_id == existing_lease_id
                            && !self.purge_pending(&existing_lease_id).await =>
                    {
                        self.check_existing_guest(req, &record).await?;
                        info!(
                            tenant = %req.tenant,
                            name = %name,
                            lease_id = %existing_lease_id,
                            "named lease reconnect: returning existing running lease"
                        );
                        let mut granted = LeaseGranted {
                            entity_id: None,
                            operation_id: None,
                            lease_id: existing_lease_id,
                            provider: record.provider,
                            sandbox_id: record.sandbox_id.clone(),
                            evidence_subject: subjects::evidence_subject(&record.lease_id),
                            deadline: record.deadline,
                            created: LeaseCreation::Existing,
                            capabilities: Vec::new(),
                        };
                        if let Err(e) = self.entity_stamp_existing(req, &mut granted).await {
                            return Err(LeaseResponse::Denied(e).into());
                        }
                        return Err(LeaseResponse::Granted(granted).into());
                    }
                    Ok(_) => {}
                    Err(e) => {
                        warn!(error = %e, tenant = %req.tenant, name = %name, "lease request denied: active lease lookup failed during named reconnect check");
                        return Err(LeaseResponse::Denied(LeaseError::Backend { message: e.to_string() }).into());
                    }
                },
                Ok(None) => {}
                Err(e) => {
                    warn!(error = %e, tenant = %req.tenant, name = %name, "lease request denied: named lease lookup failed");
                    return Err(LeaseResponse::Denied(e).into());
                }
            }

            // A lease that turned snapshots off is never auto-captured, even
            // under a name; it still reconnects by name while it runs.
            if req.persistent.is_persistent()
                && req.spec.retention().snapshots == SnapshotCaptureAccess::Allowed
                && matches!(req.spec.image(), SandboxImage::Registry { .. })
                && req.spec.snapshot_out().is_none()
            {
                let original_image = req.spec.image().clone();
                let artifact_type = if req.provider_pref.contains(&ProviderKind::Firecracker) {
                    if req
                        .provider_pref
                        .iter()
                        .any(|provider| *provider != ProviderKind::Firecracker)
                    {
                        return Err(LeaseResponse::Denied(LeaseError::InvalidSpec { reason: "automatic named persistence with Firecracker requires a Firecracker-only provider preference or an explicit snapshot_out artifact type".into() }).into());
                    }
                    ArtifactType::FirecrackerSnapshotV1
                } else {
                    ArtifactType::SandboxRootfsV1
                };
                if crate::worker_registry::lacks_snapshot_persistence(
                    self.worker_registry.as_ref(),
                    &req.provider_pref,
                    artifact_type,
                    req.spec.platform().guest,
                )
                .await
                {
                    // Every preferred provider is live and none can restore or
                    // export a snapshot, so a SnapshotTag image would be
                    // rejected by the worker. Keep the lease named but
                    // uncaptured, like `retention.snapshots = false`.
                    info!(
                        tenant = %req.tenant,
                        name = %name,
                        "named lease: preferred providers lack snapshot support, skipping automatic persistence"
                    );
                } else {
                    let tag_name = match SnapshotTagName::new(name.as_str()) {
                        Ok(tag_name) => tag_name,
                        Err(e) => {
                            warn!(error = %e, tenant = %req.tenant, name = %name, "lease request denied: invalid snapshot tag name");
                            return Err(LeaseResponse::Denied(LeaseError::InvalidSpec { reason: e.to_string() }).into());
                        }
                    };
                    let options = PersistentSnapshotOptions {
                        tag_name,
                        artifact_type,
                        target_repository: snapshot_repository_for_tenant(&req.tenant),
                        retention: None,
                        prewarm: None,
                    };
                    match with_persistence(req.spec.clone(), req.tenant.clone(), Some(original_image), options) {
                        Ok(spec) => req.spec = spec,
                        Err(e) => {
                            warn!(error = %e, tenant = %req.tenant, name = %name, "lease request denied: invalid snapshot tag name");
                            return Err(LeaseResponse::Denied(LeaseError::InvalidSpec { reason: e.to_string() }).into());
                        }
                    }
                }
            }
        }

        // Idempotency check: short-circuit on cache hit
        match self.idempotency.get(&req.tenant, req.idempotency_key.as_str()).await {
            Ok(Some(cached)) => {
                if req.spec.platform().guest.is_some()
                    || crate::worker_registry::requires_targeted_dispatch(cached.provider)
                {
                    return Err(LeaseResponse::Denied(LeaseError::Backend {
                        message: "modern cached grant has no exact request journal; inspect its lease before retrying"
                            .into(),
                    })
                    .into());
                }
                info!(
                    tenant = %req.tenant,
                    idempotency_key = %request_key_for_log(req),
                    lease_id = %cached.lease_id,
                    "idempotent lease request: returning cached grant"
                );
                return Err(LeaseResponse::Granted(LeaseGranted {
                    created: LeaseCreation::Existing,
                    ..cached
                })
                .into());
            }
            Ok(None) => {}
            Err(e) => {
                warn!(error = %e, "idempotency store read error; proceeding without cache");
            }
        }

        Ok(drive_records)
    }
}
