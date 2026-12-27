use super::*;

/// The grant that hands `record`'s lease back to a named request that found it
/// already holding the name.
fn existing_grant(record: &LeaseRecord) -> LeaseGranted {
    LeaseGranted {
        entity_id: None,
        operation_id: None,
        lease_id: record.lease_id.clone(),
        provider: record.provider,
        sandbox_id: record.sandbox_id.clone(),
        evidence_subject: subjects::evidence_subject(&record.lease_id),
        deadline: record.deadline,
        created: LeaseCreation::Existing,
        capabilities: Vec::new(),
    }
}

impl BrokerCore {
    pub(in crate::core) async fn check_existing_guest(
        &self,
        req: &LeaseRequest,
        record: &LeaseRecord,
    ) -> Result<(), LeaseResponse> {
        if req.spec.vault_binding() != record.spec.vault_binding() {
            return Err(LeaseResponse::Denied(LeaseError::InvalidSpec {
                reason: "existing lease does not match the requested vault binding".into(),
            }));
        }
        let workspace = req.spec.workspace();
        let previous_workspace = record.spec.workspace();
        if (matches!(workspace, WorkspaceSource::HostMount { .. })
            || matches!(previous_workspace, WorkspaceSource::HostMount { .. }))
            && (workspace != previous_workspace || !req.provider_pref.contains(&record.provider))
        {
            return Err(LeaseResponse::Denied(LeaseError::InvalidSpec {
                reason: "existing lease does not match the requested host workspace".into(),
            }));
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
                    }));
                }
                Ok(_) => {}
                Err(error) => return Err(LeaseResponse::Denied(backend(error))),
            }
        }
        if let Some(requirements) = req
            .required_capabilities
            .as_ref()
            .filter(|requirements| requirements.needs_cpu_time_limit.is_required())
        {
            self.current_cpu_admission_record(req, record, requirements).await?;
        }
        let previous = record.spec.platform().guest;
        let desired = req.spec.platform().guest;
        let incompatible = || {
            LeaseResponse::Denied(LeaseError::InvalidSpec {
                reason: "existing lease does not satisfy the requested guest platform".into(),
            })
        };
        let emulated = |guest: Option<trogon_sandbox_contract::GuestTarget>| {
            guest.is_some_and(|g| g.execution_mode == Some(trogon_sandbox_contract::GuestExecutionMode::Emulated))
        };
        if emulated(previous) != emulated(desired) {
            return Err(incompatible());
        }
        let Some(requested) = desired else {
            return Ok(());
        };
        let previous = previous.ok_or_else(incompatible)?;
        if previous.os != requested.os
            || previous.architecture != requested.architecture
            || previous.accelerator != requested.accelerator
        {
            return Err(incompatible());
        }
        if requested.execution_mode.is_none() || requested.execution_mode == previous.execution_mode {
            return Ok(());
        }
        if previous.execution_mode.is_some() {
            return Err(incompatible());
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
            Err(incompatible())
        }
    }

    async fn current_cpu_admission_record(
        &self,
        req: &LeaseRequest,
        record: &LeaseRecord,
        requirements: &CapabilityRequirements,
    ) -> Result<LeaseRecord, LeaseResponse> {
        let denied = || {
            LeaseResponse::Denied(LeaseError::NoWorkerSatisfiesCapabilities {
                requirements: Box::new(requirements.clone()),
            })
        };
        if record.tenant != req.tenant
            || !req.provider_pref.contains(&record.provider)
            || !super::has_cpu_admission(record)
        {
            return Err(denied());
        }
        let current = self
            .active_leases
            .get(&record.lease_id)
            .await
            .map_err(|error| LeaseResponse::Denied(backend(error)))?
            .ok_or_else(denied)?;
        if lease_ended(&current, SystemTime::now()) {
            return Err(key_lease_ended(current.lease_id));
        }
        if !super::has_cpu_admission(&current)
            || !super::super::dispatch_transaction::same_assignment(record, &current)
            || current.spec != record.spec
            || current.sandbox_id != record.sandbox_id
        {
            return Err(denied());
        }
        Ok(current)
    }

    /// Hands a running lease back to a request for its name, after the checks
    /// that make it a fit for this request. Preflight and the name claim both
    /// find running holders, and both answer through here.
    pub(super) async fn reconnect_running_holder(&self, req: &LeaseRequest, record: &LeaseRecord) -> LeaseResponse {
        if let Err(denied) = self.check_existing_guest(req, record).await {
            return denied;
        }
        let mut granted = existing_grant(record);
        match self.entity_stamp_existing(req, &mut granted).await {
            Ok(()) => LeaseResponse::Granted(granted),
            Err(error) => LeaseResponse::Denied(error),
        }
    }

    pub(in crate::core) async fn reuse_attempt_response(
        &self,
        req: &LeaseRequest,
        record: LeaseRecord,
    ) -> LeaseResponse {
        // A stopped attempt answers that its key is spent before any check on
        // the request, so every retry of an ended lease gets the same answer.
        if record.is_stopped() {
            return key_lease_ended(record.lease_id);
        }
        if let Err(denied) = self.check_existing_guest(req, &record).await {
            return denied;
        }
        let Some(requirements) = req
            .required_capabilities
            .as_ref()
            .filter(|requirements| requirements.needs_cpu_time_limit.is_required())
        else {
            return self.attempt_response(record).await;
        };
        let record = match self.current_cpu_admission_record(req, &record, requirements).await {
            Ok(record) => record,
            Err(denied) => return denied,
        };
        LeaseResponse::Granted(LeaseGranted {
            entity_id: record.entity_id,
            operation_id: None,
            lease_id: record.lease_id.clone(),
            provider: record.provider,
            sandbox_id: record.sandbox_id,
            evidence_subject: subjects::evidence_subject(&record.lease_id),
            deadline: record.deadline,
            created: LeaseCreation::Existing,
            capabilities: Vec::new(),
        })
    }

    pub(super) async fn preflight_lease_request(
        &self,
        req: &mut LeaseRequest,
        ctx: &mut CreateCtx,
    ) -> Result<
        std::collections::HashMap<trogon_sandbox_contract::DriveId, trogon_sandbox_contract::DriveRecord>,
        LeaseResponse,
    > {
        if let Err(reason) = validate_spec(req, self.lifetime.max_lease_lifetime_seconds) {
            warn!(reason = %reason, "lease request denied: invalid spec");
            self.metrics
                .record_dispatch(req.tenant.as_str(), ProviderKind::Mock, "denied_invalid_spec");
            return Err(LeaseResponse::Denied(LeaseError::InvalidSpec {
                reason: reason.to_string(),
            }));
        }

        if let Err(e) = self.lifetime.check(req) {
            warn!(error = ?e, tenant = %req.tenant, "lease request denied: lifetime policy");
            self.metrics
                .record_dispatch(req.tenant.as_str(), ProviderKind::Mock, "denied_lifetime");
            return Err(LeaseResponse::Denied(e));
        }

        let request_key = req.idempotency_key.clone();
        match self.idempotency.get_attempt(&req.tenant, &request_key).await {
            Ok(Some(record)) => {
                return Err(self.reuse_attempt_response(req, record).await);
            }
            Ok(None) => (),
            Err(error) => {
                return Err(LeaseResponse::Denied(LeaseError::Backend {
                    message: format!("dispatch journal lookup failed: {error}"),
                }));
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
                    }));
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
                        }));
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
                    }));
                }
                Err(e) => {
                    warn!(error = %e, "lease request denied: drive store lookup failed");
                    return Err(LeaseResponse::Denied(LeaseError::Backend { message: e.to_string() }));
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
            return Err(LeaseResponse::Denied(LeaseError::InvalidNetworkPolicy { reason }));
        }

        // Named-lease reconnect: if `name` already maps to a still-Running
        // lease, hand that lease back instead of creating a new one. A stale
        // (not-found, pending or ending) index entry falls through to normal
        // creation below, where it gets overwritten once the new lease is
        // granted; the snapshot-tag mechanism (not the active-lease store)
        // carries resumability across that gap.
        let mut dormant_holder = None;
        if let Some(name) = &req.name {
            match self.resolve_named_lease(&req.tenant, name.as_str()).await {
                Ok(Some(existing_lease_id)) => match self.active_leases.get(&existing_lease_id).await {
                    Ok(Some(record)) if record.tenant != req.tenant || record.lease_id != existing_lease_id => {
                        return Err(LeaseResponse::Denied(LeaseError::Backend {
                            message: "named lease index ownership mismatch".into(),
                        }));
                    }
                    Ok(Some(record))
                        if record.status == LeaseStatus::Running
                            && record.tenant == req.tenant
                            && record.lease_id == existing_lease_id
                            && !self.purge_pending(&existing_lease_id).await =>
                    {
                        info!(
                            tenant = %req.tenant,
                            name = %name,
                            lease_id = %existing_lease_id,
                            "named lease reconnect: returning existing running lease"
                        );
                        return Err(self.reconnect_running_holder(req, &record).await);
                    }
                    // A paused or dormant holder keeps its name: the request
                    // gets what a verb on it would, before any quota is taken,
                    // unless it is a retry the idempotency cache answers below.
                    Ok(Some(record))
                        if matches!(
                            record.status,
                            LeaseStatus::Paused
                                | LeaseStatus::Suspending
                                | LeaseStatus::Suspended
                                | LeaseStatus::Waking
                        ) && !self.purge_pending(&existing_lease_id).await =>
                    {
                        dormant_holder = Some(record);
                    }
                    Ok(_) => {}
                    Err(e) => {
                        warn!(error = %e, tenant = %req.tenant, name = %name, "lease request denied: active lease lookup failed during named reconnect check");
                        return Err(LeaseResponse::Denied(LeaseError::Backend { message: e.to_string() }));
                    }
                },
                Ok(None) => {}
                Err(e) => {
                    warn!(error = %e, tenant = %req.tenant, name = %name, "lease request denied: named lease lookup failed");
                    return Err(LeaseResponse::Denied(e));
                }
            }

            // A lease that turned snapshots off is never auto-captured, even
            // under a name; it still reconnects by name while it runs. A
            // request a dormant holder answers creates nothing to persist.
            if dormant_holder.is_none()
                && req.persistent.is_persistent()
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
                        return Err(LeaseResponse::Denied(LeaseError::InvalidSpec { reason: "automatic named persistence with Firecracker requires a Firecracker-only provider preference or an explicit snapshot_out artifact type".into() }));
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
                            return Err(LeaseResponse::Denied(LeaseError::InvalidSpec { reason: e.to_string() }));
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
                            return Err(LeaseResponse::Denied(LeaseError::InvalidSpec { reason: e.to_string() }));
                        }
                    }
                }
            }
        }

        // Idempotency check: short-circuit on cache hit
        match self.idempotency.get(&req.tenant, req.idempotency_key.as_str()).await {
            Ok(Some(cached)) => {
                if req.spec.platform().guest.is_some()
                    || req.spec.vault_binding().is_some()
                    || crate::worker_registry::requires_targeted_dispatch(cached.provider)
                {
                    return Err(LeaseResponse::Denied(LeaseError::Backend {
                        message: "modern cached grant has no exact request journal; inspect its lease before retrying"
                            .into(),
                    }));
                }
                info!(
                    tenant = %req.tenant,
                    idempotency_key = %request_key_for_log(req),
                    lease_id = %cached.lease_id,
                    "idempotent lease request: replaying the cached grant"
                );
                let response = self.replay_cached_grant(cached, &mut ctx.replayed).await;
                return Err(response);
            }
            Ok(None) => {}
            Err(e) => {
                warn!(error = %e, "idempotency store read error; proceeding without cache");
            }
        }

        if let Some(record) = dormant_holder {
            return Err(LeaseResponse::Denied(self.named_holder_not_running(&record).await));
        }

        Ok(drive_records)
    }
}
