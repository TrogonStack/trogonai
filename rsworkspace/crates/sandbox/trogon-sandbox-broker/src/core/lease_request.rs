use tracing::Instrument;

use super::*;

mod legacy_dispatch;
mod policy;
mod preflight;
mod selection;

fn request_key_for_log(req: &LeaseRequest) -> &str {
    match req.spec.workspace() {
        WorkspaceSource::HostMount { .. } => "[redacted]",
        _ => req.idempotency_key.as_str(),
    }
}

fn strict_cpu_requirement(req: &LeaseRequest) -> Option<CapabilityRequirements> {
    req.required_capabilities
        .as_ref()
        .filter(|requirements| requirements.needs_cpu_time_limit.is_required())
        .cloned()
}

fn has_cpu_admission(record: &LeaseRecord) -> bool {
    record.status == LeaseStatus::Running
        && record.worker_id.is_some()
        && record.epoch.is_some()
        && record.deadline > SystemTime::now()
        && !(record.provider == ProviderKind::DarwinVm
            && record
                .spec
                .platform()
                .guest
                .is_some_and(|guest| guest.execution_mode == Some(trogon_sandbox_contract::GuestExecutionMode::Native)))
        && record.dispatch_attempt.as_ref().is_some_and(|attempt| {
            attempt.required_cpu_time_limit.is_required()
                && attempt.epoch == record.epoch
                && !attempt.cleanup_started()
                && !attempt.sandbox_lost
        })
}

#[derive(Clone, Copy)]
struct InitialLeaseQuota {
    reserved: bool,
    cpu_seconds: u32,
    wall_seconds: u32,
}

impl BrokerCore {
    /// Answers a lease request once it is granted or denied, however long the
    /// launch takes. For callers inside the broker, such as the prewarm
    /// controller, that do not repeat a request.
    pub async fn handle_lease_request(&self, req: LeaseRequest) -> LeaseResponse {
        self.lease_request(req, None).await
    }

    /// Answers a lease request, or `LeaseLaunching` once a launch outlasts
    /// `lease_acquire_wait`; the launch carries on. For callers that repeat the
    /// request with the same key until it is granted, as the client does.
    pub async fn handle_repeatable_lease_request(&self, req: LeaseRequest) -> LeaseResponse {
        self.lease_request(req, Some(tokio::time::Instant::now() + self.config.lease_acquire_wait))
            .await
    }

    /// Answers `req`, or `LeaseLaunching` once `until` passes with a targeted
    /// attempt journaled. `None` waits for the outcome.
    #[tracing::instrument(skip_all, fields(tenant = %req.tenant, idempotency_key = %request_key_for_log(&req), correlation_id))]
    pub(super) async fn lease_request(&self, req: LeaseRequest, until: Option<tokio::time::Instant>) -> LeaseResponse {
        let tenant = req.tenant.clone();
        let strict_cpu = strict_cpu_requirement(&req);
        if req.operation_id.is_some() && self.operations.is_none() {
            return LeaseResponse::Denied(LeaseError::InvalidSpec { reason: "durable operations are not enabled; the requested operation cannot fall back to an untracked create".into() });
        }
        if req.operation_id.is_some() && self.operations.is_some() {
            let mut replayed = None;
            let response = self.create_operation(req, until, &mut replayed).await;
            return self
                .with_provider_capabilities_for(response, Some(&tenant), strict_cpu, replayed)
                .await;
        }
        let (Some(until), Some(core)) = (until, self.self_handle.get().and_then(std::sync::Weak::upgrade)) else {
            return self.lease_request_settled(req, CreateCtx::default()).await;
        };
        // The request runs as its own task so a slow launch can finish after
        // the caller is answered. Until a targeted attempt is journaled a
        // repeat would not find it, so the caller waits that long regardless.
        let (journaled, attempt) = tokio::sync::oneshot::channel();
        let ctx = CreateCtx {
            journaled: Some(journaled),
            ..CreateCtx::default()
        };
        let mut request = tokio::spawn(
            async move { core.lease_request_settled(req, ctx).await }.instrument(tracing::Span::current()),
        );
        let lease_id = tokio::select! {
            finished = &mut request => return joined(finished),
            Ok(lease_id) = attempt => lease_id,
        };
        match tokio::time::timeout_at(until, &mut request).await {
            Ok(finished) => joined(finished),
            Err(_) => launching(lease_id),
        }
    }

    /// Runs a plain lease request and the bookkeeping its answer settles: the
    /// entity's start and, on a denial, the name it claimed.
    async fn lease_request_settled(&self, req: LeaseRequest, mut ctx: CreateCtx) -> LeaseResponse {
        let tenant = req.tenant.clone();
        let strict_cpu = strict_cpu_requirement(&req);
        let response = self.lease_request_inner(req, &mut ctx).await;
        self.entity_finish_start(
            &tenant,
            ctx.name_claim.as_ref().map(|(_, name, _)| name.as_str()),
            ctx.name_claim.as_ref().map(|(_, _, lease)| lease),
            &response,
        )
        .await;
        // A name claimed before provisioning must not outlive a failed grant.
        if matches!(response, LeaseResponse::Denied(_))
            && let Some((tenant, name, lease_id)) = ctx.name_claim
            && let Err(e) = self.named_leases.clear_if_matches(&tenant, &name, &lease_id).await
        {
            warn!(error = %e, tenant = %tenant, name = %name, lease_id = %lease_id, "failed to release named lease claim after denied request");
        }
        self.with_provider_capabilities_for(response, Some(&tenant), strict_cpu, ctx.replayed)
            .await
    }

    /// `replayed` is the active record a replayed grant was just checked
    /// against, read again only when it is absent.
    pub(super) async fn with_provider_capabilities(
        &self,
        response: LeaseResponse,
        replayed: Option<LeaseRecord>,
    ) -> LeaseResponse {
        self.with_provider_capabilities_for(response, None, None, replayed)
            .await
    }

    async fn with_provider_capabilities_for(
        &self,
        response: LeaseResponse,
        tenant: Option<&TenantId>,
        strict_cpu: Option<CapabilityRequirements>,
        replayed: Option<LeaseRecord>,
    ) -> LeaseResponse {
        match response {
            LeaseResponse::Granted(mut granted) => {
                granted.capabilities.clear();
                let mut admitted_with_cpu_limit = false;
                let current = match replayed.filter(|record| record.lease_id == granted.lease_id) {
                    Some(record) => Ok(Some(record)),
                    None => self.active_leases.get(&granted.lease_id).await,
                };
                let selected = match current {
                    Ok(Some(record))
                        if tenant.is_none_or(|tenant| record.tenant == *tenant)
                            && record.lease_id == granted.lease_id
                            && record.provider == granted.provider
                            && record.sandbox_id == granted.sandbox_id
                            // A paused lease stays on its worker, so a grant replayed for it keeps
                            // the provider's features; cancellation and CPU admission still need it running.
                            && matches!(record.status, LeaseStatus::Running | LeaseStatus::Paused) =>
                    {
                        admitted_with_cpu_limit = has_cpu_admission(&record);
                        match record.worker_id.as_ref() {
                            Some(worker) => self
                                .worker_registry
                                .current_worker(record.provider, worker)
                                .await
                                .filter(|heartbeat| {
                                    heartbeat.worker_id == *worker
                                        && heartbeat.provider == record.provider
                                        && heartbeat.profile.provider == record.provider
                                })
                                .map(|heartbeat| (record.clone(), heartbeat.profile)),
                            None if record.dispatch_attempt.is_none() && record.epoch.is_none() => self
                                .worker_registry
                                .profile_for_provider(record.provider)
                                .await
                                .filter(|profile| profile.provider == record.provider)
                                .map(|profile| (record.clone(), profile)),
                            None => None,
                        }
                    }
                    Err(_) if strict_cpu.is_some() => {
                        return LeaseResponse::Denied(LeaseError::Backend {
                            message: "could not verify current CPU admission; retry with the same idempotency key"
                                .into(),
                        });
                    }
                    _ => None,
                };
                if let Some((record, profile)) = selected {
                    granted.capabilities = profile
                        .sdk_features()
                        .into_iter()
                        .filter(|feature| *feature != trogon_sandbox_contract::SdkFeature::CpuTimeLimit)
                        .map(|feature| feature.as_str().to_owned())
                        .collect();
                    if (profile.isolation.supports_command_cancellation.is_supported()
                        || profile.isolation.supports_command_launch_cancellation.is_supported())
                        && !self.command_readiness_for_grant(&granted, &record, &profile).await
                    {
                        granted.capabilities.retain(|feature| {
                            feature != "command_cancellation" && feature != "command_launch_cancellation"
                        });
                    }
                }
                if let Some(requirements) = strict_cpu
                    && !admitted_with_cpu_limit
                {
                    return LeaseResponse::Denied(LeaseError::NoWorkerSatisfiesCapabilities {
                        requirements: Box::new(requirements),
                    });
                }
                if admitted_with_cpu_limit {
                    granted
                        .capabilities
                        .push(trogon_sandbox_contract::SdkFeature::CpuTimeLimit.as_str().to_owned());
                }
                if self.command_logs.is_some() {
                    granted.capabilities.push("read_logs".to_owned());
                }
                LeaseResponse::Granted(granted)
            }
            other => other,
        }
    }

    /// Atomically claims `name` for `lease_id`, or resolves the existing
    /// holder by its record:
    ///
    /// - running: the holder is returned (get-or-create) once it passes the
    ///   same checks as a preflight reconnect.
    /// - paused or dormant (suspending, suspended, waking): the holder keeps
    ///   the name and the request gets the answer a verb on it gets: a
    ///   suspended lease starts waking (`LeaseWaking`), a paused one is
    ///   `LeaseNotRunning` with its id, so the caller can resume it.
    /// - pending, or no record under a mapping too young to be stale: another
    ///   request is still provisioning it, so the name conflicts and the
    ///   client asks again.
    /// - cancelling, released or failed, being purged, or no record under a
    ///   stale mapping: the name is taken over with a compare-and-swap.
    async fn claim_lease_name(
        &self,
        tenant: &TenantId,
        name: &trogon_sandbox_contract::LeaseName,
        lease_id: &LeaseId,
    ) -> Result<NameClaimOutcome, LeaseError> {
        let backend = |message: String| LeaseError::Backend { message };
        for _ in 0..4 {
            let pending_ttl = self.config.provider_dispatch_timeout;
            let (holder, pending) = match self
                .named_leases
                .claim(tenant, name.as_str(), lease_id, pending_ttl)
                .await
                .map_err(|e| backend(e.to_string()))?
            {
                NameClaim::Claimed => return self.resolve_own_name_claim(tenant, lease_id).await,
                NameClaim::Held { lease, pending, .. } => (lease, pending),
            };
            match self
                .active_leases
                .get(&holder)
                .await
                .map_err(|e| backend(e.to_string()))?
            {
                Some(record) if record.tenant != *tenant || record.lease_id != holder => {
                    return Err(backend("named lease index ownership mismatch".into()));
                }
                Some(record) if record.is_stopped() || self.purge_pending(&holder).await => {}
                Some(record) => match record.status {
                    LeaseStatus::Pending => return Err(LeaseError::NameConflict { name: name.clone() }),
                    LeaseStatus::Running => return Ok(NameClaimOutcome::Running(Box::new(record))),
                    _ => return Err(self.named_holder_not_running(&record).await),
                },
                None if pending => {
                    return Err(LeaseError::NameConflict { name: name.clone() });
                }
                None => {}
            }
            if self
                .named_leases
                .replace_if_matches(tenant, name.as_str(), &holder, lease_id, pending_ttl)
                .await
                .map_err(|e| backend(e.to_string()))?
            {
                return self.resolve_own_name_claim(tenant, lease_id).await;
            }
        }
        Err(backend("named lease claim exhausted retries".into()))
    }

    /// What a named request gets for a paused or dormant holder: the answer a
    /// verb on it gets, which can start a wake. A wake can drive a durable
    /// operation that comes back into lease requests, so the future is boxed
    /// as `Send` here to break that cycle in the compiler's `Send` check.
    pub(super) fn named_holder_not_running<'a>(
        &'a self,
        record: &'a LeaseRecord,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = LeaseError> + Send + 'a>> {
        Box::pin(self.not_running_error(record))
    }

    /// A claim won under a lease id derived from the idempotency key can be a
    /// retry of a request that already provisioned that lease; hand back the
    /// running lease, or say why a paused or dormant one is not running,
    /// instead of provisioning a second sandbox under it.
    async fn resolve_own_name_claim(
        &self,
        tenant: &TenantId,
        lease_id: &LeaseId,
    ) -> Result<NameClaimOutcome, LeaseError> {
        let existing = self
            .active_leases
            .get(lease_id)
            .await
            .map_err(|e| LeaseError::Backend { message: e.to_string() })?;
        Ok(match existing {
            Some(record) if record.tenant == *tenant && record.lease_id == *lease_id => match record.status {
                LeaseStatus::Running => NameClaimOutcome::Running(Box::new(record)),
                LeaseStatus::Paused | LeaseStatus::Suspending | LeaseStatus::Suspended | LeaseStatus::Waking => {
                    return Err(self.named_holder_not_running(&record).await);
                }
                LeaseStatus::Pending | LeaseStatus::Cancelling | LeaseStatus::Released | LeaseStatus::Failed => {
                    NameClaimOutcome::Claimed
                }
            },
            _ => NameClaimOutcome::Claimed,
        })
    }

    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        expect(telemetry_attribute_literal, reason = "the attribute key is a local literal")
    )]
    pub(super) async fn lease_request_inner(&self, mut req: LeaseRequest, ctx: &mut CreateCtx) -> LeaseResponse {
        let correlation_id = generated_correlation_id();
        tracing::Span::current().record("correlation_id", correlation_id.as_str());

        let drive_records = match self.preflight_lease_request(&mut req, ctx).await {
            Ok(records) => records,
            Err(response) => return response,
        };

        let cpu_seconds = req.spec.cpu_seconds().get();
        // The wall seconds this lease is charged and later refunded. A no-TTL
        // lease has no deadline to price, so it is charged the operator's
        // lifetime cap: the most any capped lease could hold.
        let ttl_seconds = ctx.quota_reservation.as_ref().map_or_else(
            || {
                if req.spec.no_ttl().is_unbounded() {
                    self.lifetime.max_lease_lifetime_seconds
                } else {
                    req.ttl_seconds
                }
            },
            |reservation| reservation.wall_seconds,
        );
        let tenant = req.tenant.clone();
        let prewarm = req.prewarm;
        // Every way worker selection can pick a targeted worker: the targeted
        // attempt reserves its own receipt, so quota is reserved here only
        // when the pick cannot be targeted.
        let potentially_targeted = req.spec.platform().guest.is_some()
            || strict_cpu_requirement(&req).is_some()
            || req.provider_pref.iter().copied().any(|provider| {
                crate::worker_registry::requires_targeted_dispatch(provider)
                    || crate::worker_registry::prefers_targeted_dispatch(provider)
            });
        let mut initial_quota_reserved = false;

        let native_snapshot_provider = match self.check_lease_policy(&req, ctx).await {
            Ok(provider) => provider,
            Err(response) => return response,
        };
        if !potentially_targeted && (!prewarm.is_prewarm() || ctx.operation.is_some()) {
            if let Err(error) = self
                .reserve_initial_quota(ctx, &tenant, cpu_seconds, ttl_seconds, prewarm)
                .await
            {
                return LeaseResponse::Denied(error);
            }
            initial_quota_reserved = true;
        }

        let selection::SelectedLease {
            mut dispatch_req,
            tag_resolved_digest,
            selection,
            reservation,
        } = match self
            .select_lease_worker(
                &req,
                ctx,
                &drive_records,
                native_snapshot_provider,
                InitialLeaseQuota {
                    reserved: initial_quota_reserved,
                    cpu_seconds,
                    wall_seconds: ttl_seconds,
                },
            )
            .await
        {
            Ok(selected) => selected,
            Err(response) => return response,
        };
        let snapshot_digest = tag_resolved_digest
            .as_ref()
            .or_else(|| dispatch_req.spec.image().snapshot_digest());

        let kind = selection.provider;
        // The worker of the chosen provider gets only its own native options.
        dispatch_req.native = req.native.as_ref().and_then(|native| native_for_provider(native, kind));
        if selection.worker_id.is_none()
            && (!prewarm.is_prewarm() || ctx.operation.is_some())
            && !initial_quota_reserved
        {
            if let Err(error) = self
                .reserve_initial_quota(ctx, &tenant, cpu_seconds, ttl_seconds, prewarm)
                .await
            {
                return LeaseResponse::Denied(error);
            }
            initial_quota_reserved = true;
        }
        if selection.locality_hit {
            self.metrics
                .locality_hit_total
                .with_label_values(&[trogon_sandbox_protocol::subjects::provider_token(kind)])
                .inc();
        }

        if matches!(
            kind,
            trogon_sandbox_contract::ProviderKind::K8sMicroVm
                | trogon_sandbox_contract::ProviderKind::Daytona
                | trogon_sandbox_contract::ProviderKind::Modal
                | trogon_sandbox_contract::ProviderKind::Hyperlight
                | trogon_sandbox_contract::ProviderKind::Substrate
                | trogon_sandbox_contract::ProviderKind::Firecracker
                | trogon_sandbox_contract::ProviderKind::Fly
                | trogon_sandbox_contract::ProviderKind::Proxmox
                | trogon_sandbox_contract::ProviderKind::E2b
                | trogon_sandbox_contract::ProviderKind::Vercel
                | trogon_sandbox_contract::ProviderKind::Space
                | trogon_sandbox_contract::ProviderKind::Agent37
                | trogon_sandbox_contract::ProviderKind::Instabox
                | trogon_sandbox_contract::ProviderKind::Celesto
                | trogon_sandbox_contract::ProviderKind::Virtax
                | trogon_sandbox_contract::ProviderKind::DockerSandboxes
                | trogon_sandbox_contract::ProviderKind::Wasmcloud
                | trogon_sandbox_contract::ProviderKind::Wasmkernel
        ) && let WorkspaceSource::HostMount { .. } = &req.spec.workspace()
        {
            self.refund_initial_quota(initial_quota_reserved, &tenant, cpu_seconds, ttl_seconds, ctx)
                .await;
            warn!(tenant = %tenant, "lease request denied: provider cannot access host_mount workspaces");
            return LeaseResponse::Denied(LeaseError::InvalidSpec {
                reason: "host_mount workspaces are not supported by this provider".to_string(),
            });
        }

        if kind == trogon_sandbox_contract::ProviderKind::Substrate
            && let Some(reason) = substrate_unsupported_spec_reason(&req.spec)
        {
            self.refund_initial_quota(initial_quota_reserved, &tenant, cpu_seconds, ttl_seconds, ctx)
                .await;
            warn!(tenant = %tenant, reason = %reason, "lease request denied: spec not supported on substrate");
            return LeaseResponse::Denied(LeaseError::InvalidSpec { reason });
        }

        if let Err(e) = self.host_import_policy.validate(&tenant, &req.host_imports).await {
            self.refund_initial_quota(initial_quota_reserved, &tenant, cpu_seconds, ttl_seconds, ctx)
                .await;
            warn!(tenant = %tenant, "lease request denied: host_import policy rejected");
            return LeaseResponse::Denied(e);
        }

        if let Err(e) = self
            .hardening_override_policy
            .validate(&tenant, &req.spec.platform().container)
        {
            self.refund_initial_quota(initial_quota_reserved, &tenant, cpu_seconds, ttl_seconds, ctx)
                .await;
            warn!(tenant = %tenant, "lease request denied: hardening override policy rejected");
            return LeaseResponse::Denied(e);
        }

        let lease_id = match (&ctx.preassigned, &req.name) {
            (Some(chosen), _) => chosen.lease_id.clone(),
            (None, Some(name)) => derived_named_lease_id(&tenant, name.as_str(), req.idempotency_key.as_str()),
            (None, None) => generated_lease_id(),
        };
        let deadline = if req.spec.no_ttl().is_unbounded() {
            SystemTime::now() + LifetimePolicy::NO_TTL_DEADLINE_OFFSET
        } else {
            SystemTime::now() + Duration::from_secs(u64::from(ttl_seconds))
        };

        let mut entity_id: Option<trogon_sandbox_contract::SandboxEntityId> = None;
        if let Some(name) = &req.name {
            match self.claim_lease_name(&tenant, name, &lease_id).await {
                Ok(NameClaimOutcome::Claimed) => {
                    ctx.name_claim = Some((tenant.clone(), name.to_string(), lease_id.clone()));
                    match self
                        .entity_begin_start(&req, &lease_id, tag_resolved_digest.as_ref())
                        .await
                    {
                        Ok(id) => entity_id = id,
                        Err(e) => {
                            self.refund_initial_quota(initial_quota_reserved, &tenant, cpu_seconds, ttl_seconds, ctx)
                                .await;
                            return LeaseResponse::Denied(e);
                        }
                    }
                }
                Ok(NameClaimOutcome::Running(record)) => {
                    let response = self.reconnect_running_holder(&req, &record).await;
                    self.refund_initial_quota(initial_quota_reserved, &tenant, cpu_seconds, ttl_seconds, ctx)
                        .await;
                    info!(
                        tenant = %tenant,
                        name = %name,
                        lease_id = %record.lease_id,
                        granted = matches!(response, LeaseResponse::Granted(_)),
                        "named lease claim lost: reconnecting the running lease"
                    );
                    return response;
                }
                Err(e) => {
                    self.refund_initial_quota(initial_quota_reserved, &tenant, cpu_seconds, ttl_seconds, ctx)
                        .await;
                    warn!(tenant = %tenant, name = %name, "lease request denied: named lease claim failed");
                    return LeaseResponse::Denied(e);
                }
            }
        }

        if let Some(digest) = &tag_resolved_digest
            && let Err(e) = self.resolved_digests.record(&lease_id, digest).await
        {
            self.refund_initial_quota(initial_quota_reserved, &tenant, cpu_seconds, ttl_seconds, ctx)
                .await;
            warn!(error = %e, "lease request denied: resolved digest record failed");
            return LeaseResponse::Denied(LeaseError::Backend { message: e.to_string() });
        }

        if let Some(digest) = snapshot_digest
            && let Err(e) = self.snapshot_pins.pin(&lease_id, digest).await
        {
            self.refund_initial_quota(initial_quota_reserved, &tenant, cpu_seconds, ttl_seconds, ctx)
                .await;
            warn!(error = %e, "lease request denied: snapshot digest pin failed");
            return LeaseResponse::Denied(LeaseError::Backend { message: e.to_string() });
        }

        if let Some(digest) = snapshot_digest
            && let Err(e) = self.snapshot_last_used.touch(digest, SystemTime::now()).await
        {
            warn!(
                error = %e,
                digest = %digest,
                "failed to record snapshot last-used timestamp; retention age reset-on-use degraded for this lease"
            );
        }

        if let Some(worker_id) = selection.worker_id {
            let target = trogon_sandbox_contract::DispatchTarget {
                worker_id,
                attempt_id: match &ctx.preassigned {
                    Some(chosen) => chosen.attempt_id.clone(),
                    None => match generated_attempt_id() {
                        Ok(attempt_id) => attempt_id,
                        Err(error) => return LeaseResponse::Denied(backend(error.to_string())),
                    },
                },
                epoch: None,
            };
            return self
                .dispatch_targeted(dispatch_transaction::TargetedAdmission {
                    entity_id,
                    lease_id,
                    provider: kind,
                    target,
                    request: req,
                    dispatch: dispatch_req,
                    drive_records,
                    correlation_id,
                    deadline,
                    operation: ctx.operation.clone(),
                    reservation,
                    journaled: ctx.journaled.take(),
                    // A receipt held under the preassigned attempt id, saved
                    // by an earlier drive or reserved before the pick.
                    held_quota: ctx.quota_reservation.clone(),
                })
                .await;
        }

        let restored_from = snapshot_digest.cloned();
        self.dispatch_legacy_lease(
            legacy_dispatch::LegacyLeaseAdmission {
                req,
                dispatch_req,
                drive_records,
                correlation_id,
                lease_id,
                kind,
                deadline,
                entity_id,
                snapshot_digest: restored_from,
                quota: InitialLeaseQuota {
                    reserved: initial_quota_reserved,
                    cpu_seconds,
                    wall_seconds: ttl_seconds,
                },
            },
            ctx,
        )
        .await
    }
}
