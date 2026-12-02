use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, oneshot, watch};
use tokio::time::{Instant, timeout, timeout_at};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use trogon_sandbox_contract::{
    CancelIntent, LeaseAttemptIdentity, LeaseId, ProviderCleanupRequest, ProviderCleanupResponse, ProviderLease,
    SandboxId, TenantId,
};
use trogon_sandbox_protocol::subjects::evidence_subject;
use trogon_sandbox_protocol::{
    AttemptLedger, AttemptLedgerError, AttemptPhase, AuthorityResourceId, AuthorityTaskScope, CleanupState,
    LifecycleEmitter, refused_cleanup,
};
use uuid::Uuid;

use crate::active_lease::ActiveLease;
use crate::admission_state::AdmissionState;
use crate::attempt::Attempt;
use crate::attempt_files;
use crate::retire_error::RetireError;
use crate::retire_outcome::RetireOutcome;
use crate::stuck_workload::StuckWorkload;
use crate::{
    HostControlError, HostIncarnation, ImageRetireOutcome, ReclaimError, ReconcileError, ReconcileReport,
    ReconcileSource, WasmcloudConfig, WasmcloudLeaseError, WasmcloudPorts, WorkloadName, WorkloadOwner,
};

pub(crate) type EmitterFactory = Box<dyn Fn(&LeaseId) -> Arc<dyn LifecycleEmitter> + Send + Sync>;
type AllocationReply = oneshot::Sender<Result<ProviderLease, WasmcloudLeaseError>>;

const IMAGE_RETIRE_TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) struct ProviderState {
    pub(crate) ports: WasmcloudPorts,
    pub(crate) config: WasmcloudConfig,
    pub(crate) ledger: Arc<AttemptLedger>,
    pub(crate) emitters: EmitterFactory,
    pub(crate) admission: Mutex<AdmissionState>,
    stuck: Mutex<BTreeMap<String, StuckWorkload>>,
    pending_images: Mutex<BTreeSet<String>>,
    pub(crate) scope: AuthorityTaskScope,
}

impl ProviderState {
    pub(crate) fn new(
        ports: WasmcloudPorts,
        config: WasmcloudConfig,
        ledger: Arc<AttemptLedger>,
        emitters: EmitterFactory,
    ) -> Self {
        Self {
            ports,
            config,
            ledger,
            emitters,
            admission: Mutex::default(),
            stuck: Mutex::default(),
            pending_images: Mutex::default(),
            scope: AuthorityTaskScope::default(),
        }
    }

    async fn occupied_slots(&self, admission: &mut AdmissionState, states: &[CleanupState]) -> usize {
        admission.reservations.retain(|_, permit| permit.strong_count() > 0);
        admission.runaways.retain(|identity, host| {
            if self.ports.host.has_restarted(host) {
                info!(lease = %identity.lease_id, host = %host.host, "host restarted; releasing runaway guest slot");
                return false;
            }
            true
        });
        let mut slots: HashSet<(&str, &str)> = admission
            .active
            .keys()
            .chain(admission.reservations.keys())
            .chain(admission.runaways.keys())
            .chain(
                states
                    .iter()
                    .filter(|state| state.receipt.is_some() && !state.backend_cleaned)
                    .map(|state| &state.identity),
            )
            .map(|id| (id.lease_id.as_str(), id.target.attempt_id.as_str()))
            .collect();
        let stuck = self.stuck.lock().await;
        slots.extend(
            stuck
                .values()
                .map(|item| (item.owner.lease.as_str(), item.owner.attempt.as_str())),
        );
        slots.len()
    }

    pub(crate) async fn occupied(&self) -> usize {
        let mut admission = self.admission.lock().await;
        match self.ledger.try_states().await {
            Ok(states) => self.occupied_slots(&mut admission, &states).await,
            Err(error) => {
                warn!(%error, "could not read occupancy; advertising no available slots");
                self.config.max_concurrent_leases as usize
            }
        }
    }

    /// The drive task owns cleanup even when its caller drops the dispatch future.
    pub(crate) async fn allocate(
        self: &Arc<Self>,
        request: &trogon_sandbox_contract::LeaseRequest,
        identity: &LeaseAttemptIdentity,
    ) -> Result<ProviderLease, WasmcloudLeaseError> {
        let deadline = Instant::now() + Duration::from_secs(request.ttl_seconds.into());
        let lease_id = &identity.lease_id;
        let attempt_id = identity.target.attempt_id.as_str().to_owned();
        let name = WorkloadName::for_attempt(lease_id.as_str(), &attempt_id).to_string();
        let sandbox_id = SandboxId::new(name.clone())?;
        let receipt = ProviderLease {
            sandbox_id: sandbox_id.clone(),
            evidence_subject: evidence_subject(lease_id),
            worker_id: Some(self.ledger.worker_id().clone()),
            attempt_id: Some(identity.target.attempt_id.clone()),
            epoch: identity.target.epoch,
        };
        let mut admission = self.admission.lock().await;
        admission.maintenance.retain(|_, permit| permit.strong_count() > 0);
        if admission.closed {
            return Err(WasmcloudLeaseError::ShuttingDown);
        }
        let states = self.ledger.try_states().await?;
        if admission.maintenance.contains_key(&name)
            || states
                .iter()
                .any(|state| state.identity == *identity && state.phase == AttemptPhase::CleanupRequested)
        {
            return Err(AttemptLedgerError::CancelledDuringAllocation.into());
        }
        if admission.active.keys().any(|current| current.lease_id == *lease_id)
            || states.iter().any(|state| {
                state.identity.lease_id == *lease_id
                    && state.identity != *identity
                    && state.receipt.is_some()
                    && !state.backend_cleaned
            })
        {
            return Err(WasmcloudLeaseError::StillRetained);
        }
        let max = self.config.max_concurrent_leases;
        if self.occupied_slots(&mut admission, &states).await >= max as usize {
            return Err(WasmcloudLeaseError::AtCapacity { max });
        }
        self.ports.host.register_workload(&self.config.namespace, &name)?;
        self.ledger.record_backend_receipt(identity, receipt.clone()).await?;
        let (finished, watching) = watch::channel(false);
        let cancel = CancellationToken::new();
        let (resource, completion) = self
            .scope
            .track(lease_id.clone(), format!("wasmcloud-{}", Uuid::new_v4()))?;
        let held = Arc::new(ActiveLease {
            resource,
            completion,
            cancel: cancel.clone(),
            finished: watching,
        });
        let reservation = Arc::new(());
        admission
            .reservations
            .insert(identity.clone(), Arc::downgrade(&reservation));
        admission.active.insert(identity.clone(), Arc::clone(&held));
        let attempt = Attempt {
            request: request.clone(),
            deadline,
            reservation,
            identity: identity.clone(),
            lease_id: lease_id.clone(),
            attempt_id: attempt_id.clone(),
            owner: WorkloadOwner::new(self.ledger.worker_id().as_str(), lease_id.as_str(), attempt_id),
            name,
            sandbox_id,
            emitter: (self.emitters)(lease_id),
            cancel,
        };
        let (reply, receive) = oneshot::channel();
        tokio::spawn(Arc::clone(self).drive(held, attempt, receipt, finished, reply));
        drop(admission);
        receive.await.unwrap_or(Err(WasmcloudLeaseError::TaskEnded))
    }

    async fn drive(
        self: Arc<Self>,
        held: Arc<ActiveLease>,
        attempt: Attempt,
        receipt: ProviderLease,
        finished: watch::Sender<bool>,
        mut reply: AllocationReply,
    ) {
        let result = {
            let running = self.run_attempt(&attempt);
            tokio::pin!(running);
            tokio::select! {
                result = &mut running => result,
                () = reply.closed() => {
                    held.cancel.cancel();
                    running.await
                }
            }
        };
        let identity = attempt.identity.clone();
        drop(attempt);
        held.completion.confirm();
        self.admission.lock().await.active.remove(&identity);
        let _ = finished.send(true);
        let _ = reply.send(result.map(|()| receipt));
    }

    pub(crate) async fn hold_runaway(&self, identity: &LeaseAttemptIdentity, host: HostIncarnation) {
        warn!(lease = %identity.lease_id, host = %host.host, "run outcome is unknown; holding the slot until a host or worker restart");
        self.admission.lock().await.runaways.insert(identity.clone(), host);
    }

    pub(crate) async fn retire(
        &self,
        lease: &LeaseId,
        resource: &AuthorityResourceId,
    ) -> Result<RetireOutcome, RetireError> {
        if self.scope.is_completed(lease, resource) {
            return Ok(RetireOutcome::Settled);
        }
        let held = self
            .admission
            .lock()
            .await
            .active
            .iter()
            .find(|(id, held)| &id.lease_id == lease && &held.resource == resource)
            .map(|(_, held)| held.clone());
        let Some(held) = held else {
            return Ok(RetireOutcome::Stale);
        };
        held.cancel.cancel();
        let mut finished = held.finished.clone();
        while !*finished.borrow_and_update() {
            finished.changed().await.map_err(|_| RetireError::NoReceipt)?;
        }
        Ok(RetireOutcome::Purged)
    }

    pub(crate) async fn shutdown(&self, deadline: Instant) {
        let runs = {
            let mut admission = self.admission.lock().await;
            admission.closed = true;
            admission.active.values().cloned().collect::<Vec<_>>()
        };
        for held in &runs {
            held.cancel.cancel();
        }
        let drained = async {
            for held in runs {
                let mut finished = held.finished.clone();
                while !*finished.borrow_and_update() {
                    if finished.changed().await.is_err() {
                        break;
                    }
                }
            }
        };
        if timeout_at(deadline, drained).await.is_err() {
            warn!("shutdown deadline elapsed with attempts still draining");
        }
    }

    pub(crate) async fn reclaim_workload(&self, name: &str, candidate: StuckWorkload) -> Result<bool, ReclaimError> {
        let settle = if candidate.ambiguous_start {
            self.config.apply_settle_window
        } else {
            Duration::ZERO
        };
        let result = crate::reclaim::reclaim(
            self.ports.host.as_ref(),
            &self.config.namespace,
            name,
            &candidate.owner,
            self.config.reclaim_timeout,
            self.config.poll_interval,
            settle,
        )
        .await;
        match result {
            Ok(deleted) => {
                self.stuck.lock().await.remove(name);
                self.retire_image(name).await;
                Ok(deleted)
            }
            Err(ReclaimError::Foreign(held)) => {
                warn!(workload = %held, "the workload belongs to another attempt and was left alone");
                self.stuck.lock().await.remove(name);
                Ok(false)
            }
            Err(error) => {
                self.stuck.lock().await.insert(name.to_owned(), candidate);
                Err(error)
            }
        }
    }

    async fn reserve_maintenance(&self, name: &str, owner: &WorkloadOwner) -> Option<Arc<()>> {
        let mut admission = self.admission.lock().await;
        admission.maintenance.retain(|_, permit| permit.strong_count() > 0);
        let live = admission
            .active
            .keys()
            .any(|id| id.lease_id.as_str() == owner.lease && id.target.attempt_id.as_str() == owner.attempt);
        if live || admission.maintenance.contains_key(name) {
            return None;
        }
        let permit = Arc::new(());
        admission.maintenance.insert(name.to_owned(), Arc::downgrade(&permit));
        Some(permit)
    }

    pub(crate) async fn retry_stuck(&self) {
        let stuck = self.stuck.lock().await.clone();
        for (name, candidate) in stuck {
            let Some(_maintenance) = self.reserve_maintenance(&name, &candidate.owner).await else {
                continue;
            };
            match self.reclaim_workload(&name, candidate.clone()).await {
                Ok(_) => {
                    if let Err(error) = self.mark_cleaned(&name, candidate.identity.as_ref()).await {
                        warn!(workload = %name, %error, "could not record confirmed workload cleanup");
                        self.stuck.lock().await.insert(name.clone(), candidate);
                    }
                }
                Err(error) => warn!(workload = %name, %error, "workload delete still unconfirmed"),
            }
        }
        self.retry_images().await;
    }

    pub(crate) async fn cleanup(
        &self,
        request: &ProviderCleanupRequest,
        tenant: Option<&TenantId>,
    ) -> ProviderCleanupResponse {
        let admission = self.admission.lock().await;
        let cleanup = self
            .ledger
            .cleanup(request, tenant, |state| async move { self.teardown(state).await });
        tokio::pin!(cleanup);
        // Advance the cleanup through its ledger transaction first. It may then wait for the
        // dispatch gate. Registration holds the same mutex and sees the durable cleanup marker.
        tokio::select! {
            biased;
            response = &mut cleanup => {
                drop(admission);
                return self.finalize_cleanup(response);
            },
            states = self.ledger.try_states() => {
                match states {
                    Ok(states) => {
                        if let Some(state) = states.iter().find(|state| state.identity == request.identity) {
                            if tenant.is_some_and(|signed| state.tenant.as_ref().is_some_and(|owner| owner != signed)) {
                                return refused_cleanup(request);
                            }
                            if state.phase == AttemptPhase::CleanupRequested
                                && let Some(held) = admission.active.get(&request.identity)
                            {
                                held.cancel.cancel();
                            }
                        }
                    }
                    Err(error) => return ProviderCleanupResponse::Failed {
                        identity: request.identity.clone(),
                        message: error.to_string(),
                    },
                }
            }
        }
        drop(admission);
        self.finalize_cleanup(cleanup.await)
    }

    fn finalize_cleanup(&self, response: ProviderCleanupResponse) -> ProviderCleanupResponse {
        if let ProviderCleanupResponse::Cleaned { identity, .. } = &response {
            let name = WorkloadName::for_attempt(identity.lease_id.as_str(), identity.target.attempt_id.as_str());
            self.forget_placement(name.as_str());
        }
        response
    }

    async fn teardown(&self, state: CleanupState) -> Result<(), ReclaimError> {
        if state.backend_cleaned {
            return Ok(());
        }
        let Some(receipt) = state.receipt.as_ref() else {
            return Ok(());
        };
        let name = receipt.sandbox_id.as_str();
        let ambiguous = self
            .stuck
            .lock()
            .await
            .get(name)
            .is_some_and(|item| item.ambiguous_start);
        self.reclaim_workload(name, self.candidate(&state, ambiguous)).await?;
        Ok(())
    }

    fn candidate(&self, state: &CleanupState, ambiguous_start: bool) -> StuckWorkload {
        StuckWorkload {
            owner: WorkloadOwner::new(
                self.ledger.worker_id().as_str(),
                state.identity.lease_id.as_str(),
                state.identity.target.attempt_id.as_str(),
            ),
            identity: Some(state.identity.clone()),
            ambiguous_start,
        }
    }

    fn forget_placement(&self, name: &str) {
        if let Err(error) = self.ports.host.forget_placement(&self.config.namespace, name) {
            warn!(workload = %name, %error, "could not remove settled placement");
        }
    }

    async fn mark_cleaned(&self, name: &str, identity: Option<&LeaseAttemptIdentity>) -> Result<(), ReconcileError> {
        if let Some(identity) = identity {
            let request = ProviderCleanupRequest {
                identity: identity.clone(),
                intent: CancelIntent::Release,
            };
            if let ProviderCleanupResponse::Failed { message, .. } = self
                .ledger
                .cleanup(&request, None, |_| async { Ok::<_, ReclaimError>(()) })
                .await
            {
                return Err(ReconcileError::MarkCleaned {
                    name: name.to_owned(),
                    message,
                });
            }
        }
        self.forget_placement(name);
        Ok(())
    }

    pub(crate) async fn mark_image_pending(&self, name: &str) -> std::io::Result<()> {
        if let Some(directory) = &self.config.attempt_files {
            attempt_files::write(&directory.join("images"), name, "")?;
        }
        self.pending_images.lock().await.insert(name.to_owned());
        Ok(())
    }

    pub(crate) async fn retire_image(&self, name: &str) {
        if !self.pending_images.lock().await.contains(name) {
            return;
        }
        let repository = self.config.publish.repository(name);
        match timeout(IMAGE_RETIRE_TIMEOUT, self.ports.images.retire(&repository)).await {
            Ok(Ok(ImageRetireOutcome::Absent)) => {}
            Ok(Ok(ImageRetireOutcome::Deleted(manifests))) => {
                info!(%repository, manifests, "deleted the published image");
            }
            Ok(Ok(ImageRetireOutcome::DeleteUnsupported { tags })) => {
                warn!(%repository, tags, "the registry does not allow deleting manifests; image retirement remains pending");
                return;
            }
            Ok(Err(error)) => {
                warn!(%repository, %error, "could not delete the published image");
                return;
            }
            Err(_) => {
                warn!(%repository, "image retirement timed out");
                return;
            }
        }
        if let Some(directory) = &self.config.attempt_files
            && let Err(error) = attempt_files::remove(&directory.join("images"), name)
        {
            warn!(%repository, %error, "could not clear the image retirement marker");
            return;
        }
        self.pending_images.lock().await.remove(name);
    }

    async fn retry_images(&self) {
        let pending = self.pending_images.lock().await.clone();
        for name in pending {
            let admission = self.admission.lock().await;
            if admission.active.keys().any(|id| {
                WorkloadName::for_attempt(id.lease_id.as_str(), id.target.attempt_id.as_str()).as_str() == name
            }) || self.stuck.lock().await.contains_key(&name)
            {
                continue;
            }
            drop(admission);
            self.retire_image(&name).await;
        }
    }

    pub(crate) async fn reconcile(&self) -> Result<ReconcileReport, ReconcileError> {
        if let Some(directory) = &self.config.attempt_files {
            let pending = attempt_files::entries(&directory.join("images")).map_err(ReconcileError::ImageJournal)?;
            self.pending_images.lock().await.extend(pending);
        }
        let worker = self.ledger.worker_id().as_str();
        let mut report = ReconcileReport::default();
        let mut candidates = BTreeMap::new();
        match timeout(
            self.config.reclaim_timeout,
            self.ports.host.list(&self.config.namespace),
        )
        .await
        {
            Ok(Ok(entries)) => {
                for entry in entries {
                    match WorkloadOwner::of(&entry) {
                        Some(owner) if owner.worker == worker => {
                            candidates.insert(
                                entry.name,
                                StuckWorkload {
                                    identity: None,
                                    owner,
                                    ambiguous_start: false,
                                },
                            );
                        }
                        Some(_) => report.foreign += 1,
                        None => {}
                    }
                }
            }
            Ok(Err(HostControlError::ListUnsupported)) => report.source = ReconcileSource::Ledger,
            Ok(Err(error)) => return Err(error.into()),
            Err(_) => return Err(HostControlError::Timeout.into()),
        }
        for state in self.ledger.try_states().await? {
            if let Some(receipt) = state.receipt.as_ref().filter(|_| !state.backend_cleaned) {
                candidates.insert(
                    receipt.sandbox_id.as_str().to_owned(),
                    self.candidate(&state, !state.adoptable()),
                );
            }
        }
        for (name, candidate) in candidates {
            let Some(_maintenance) = self.reserve_maintenance(&name, &candidate.owner).await else {
                report.kept += 1;
                continue;
            };
            self.mark_image_pending(&name)
                .await
                .map_err(ReconcileError::ImageJournal)?;
            match self.reclaim_workload(&name, candidate.clone()).await {
                Ok(deleted) => {
                    self.mark_cleaned(&name, candidate.identity.as_ref()).await?;
                    if deleted {
                        report.deleted.push(name);
                    }
                }
                Err(error) => {
                    warn!(workload = %name, %error, "could not confirm the delete of an unclaimed workload");
                    report.stuck.push(name);
                }
            }
        }
        self.retry_images().await;
        Ok(report)
    }
}
