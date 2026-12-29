use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use tokio::sync::watch;

use super::SessionLeaseScope;
use crate::TenantAccount;

/// Exact grants for one tenant's Session stream. Each install creates a
/// private channel. Closing it withdraws all retained leases for that grant.
#[derive(Debug)]
pub struct SessionLeaseGrants {
    tenant: TenantAccount,
    capacity: NonZeroUsize,
    inner: Mutex<GrantsState>,
}

#[derive(Debug)]
struct GrantsState {
    slots: HashMap<SessionLeaseScope, watch::Sender<u64>>,
    revision: u64,
}

/// Revocation authority for one install. Channel identity survives neither
/// replacement nor removal followed by reinstallation of the same scope.
#[derive(Debug)]
pub struct SessionLeaseGrantHandle {
    scope: SessionLeaseScope,
    generation: watch::Receiver<u64>,
}

impl SessionLeaseGrantHandle {
    pub fn scope(&self) -> &SessionLeaseScope {
        &self.scope
    }
}

/// Admission retained through custody and reply publication.
#[derive(Debug)]
pub struct LiveSessionLease {
    scope: SessionLeaseScope,
    generation: watch::Receiver<u64>,
    deadline: Instant,
    revision: u64,
}

impl LiveSessionLease {
    pub fn scope(&self) -> &SessionLeaseScope {
        &self.scope
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    pub fn issuer_invalidation_revision(&self) -> u64 {
        self.revision
    }

    pub fn require_live(&self) -> Result<(), SessionLeaseNotGranted> {
        if Instant::now() >= self.deadline {
            return Err(SessionLeaseNotGranted::Deadline);
        }
        match self.generation.has_changed() {
            Err(_) => Err(SessionLeaseNotGranted::Withdrawn),
            Ok(true) => Err(SessionLeaseNotGranted::InvalidationRevision),
            Ok(false) => Ok(()),
        }
    }

    pub async fn withdrawn(&self) {
        let mut generation = self.generation.clone();
        tokio::select! {
            _ = generation.changed() => {}
            () = tokio::time::sleep_until(self.deadline.into()) => {}
        }
    }
}

impl SessionLeaseGrants {
    /// The initial revision is the fixed catch-up boundary of the issuer's
    /// invalidation watch. Install grants only after custody reconciliation.
    pub fn new(tenant: TenantAccount, capacity: NonZeroUsize, initial_revision: u64) -> Self {
        Self {
            tenant,
            capacity,
            inner: Mutex::new(GrantsState {
                slots: HashMap::new(),
                revision: initial_revision,
            }),
        }
    }

    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    fn lock(&self) -> MutexGuard<'_, GrantsState> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn install(&self, scope: SessionLeaseScope) -> Result<SessionLeaseGrantHandle, SessionLeaseAccessError> {
        if scope.tenant() != &self.tenant {
            return Err(SessionLeaseAccessError::Tenant);
        }
        let mut state = self.lock();
        if !state.slots.contains_key(&scope) && state.slots.len() >= self.capacity.get() {
            return Err(SessionLeaseAccessError::Capacity);
        }
        let (live, generation) = watch::channel(state.revision);
        state.slots.insert(scope.clone(), live);
        Ok(SessionLeaseGrantHandle { scope, generation })
    }

    pub fn withdraw(&self, handle: SessionLeaseGrantHandle) -> Result<(), SessionLeaseAccessError> {
        let mut state = self.lock();
        if !state
            .slots
            .get(&handle.scope)
            .is_some_and(|slot| slot.subscribe().same_channel(&handle.generation))
        {
            return Err(SessionLeaseAccessError::StaleHandle);
        }
        state.slots.remove(&handle.scope);
        Ok(())
    }

    /// Called by the tenant's Session watch after applying an invalidation.
    pub fn apply_invalidation(&self, revision: u64) {
        let mut state = self.lock();
        if revision > state.revision {
            state.revision = revision;
            for slot in state.slots.values() {
                slot.send_replace(revision);
            }
        }
    }

    /// Drop all live authorizations if the trusted watch is lost.
    pub fn withdraw_all(&self) {
        self.lock().slots.clear();
    }

    pub fn retain(
        &self,
        scope: &SessionLeaseScope,
        deadline: Instant,
    ) -> Result<LiveSessionLease, SessionLeaseNotGranted> {
        let state = self.lock();
        if Instant::now() >= deadline {
            return Err(SessionLeaseNotGranted::Deadline);
        }
        let slot = state.slots.get(scope).ok_or(SessionLeaseNotGranted::Missing)?;
        Ok(LiveSessionLease {
            scope: scope.clone(),
            generation: slot.subscribe(),
            deadline,
            revision: state.revision,
        })
    }

    pub fn authorize_subject(
        &self,
        subject: &str,
        deadline: Instant,
    ) -> Result<LiveSessionLease, SessionLeaseNotGranted> {
        let scope = SessionLeaseScope::parse(subject).map_err(|_| SessionLeaseNotGranted::Subject)?;
        self.retain(&scope, deadline)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SessionLeaseAccessError {
    #[error("the Session grant belongs to another tenant")]
    Tenant,
    #[error("session lease grant capacity is exhausted")]
    Capacity,
    #[error("session lease grant handle does not name the live generation")]
    StaleHandle,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SessionLeaseNotGranted {
    #[error("session lease subject is not an exact SESSION_EVENTS lease scope")]
    Subject,
    #[error("session lease scope has no live grant")]
    Missing,
    #[error("session lease grant was withdrawn or replaced")]
    Withdrawn,
    #[error("session lease deadline has passed")]
    Deadline,
    #[error("session lease invalidation revision lags the series watermark")]
    InvalidationRevision,
}
