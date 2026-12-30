use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use tokio::sync::watch;
use trogon_key_custody::session_invalidation::{
    SessionInvalidationDenied, SessionInvalidationReady, SessionInvalidationReceiver,
};
use trogon_sealing::{SeriesId, StoreName, StreamName, TenantId};

use super::{SESSION_EVENTS_STORE, SessionLeaseScope};
use crate::TenantAccount;

/// Exact grants for one tenant's Session stream. Each install creates a
/// private channel. Closing it withdraws all retained leases for that grant.
///
/// Production instances bind [`Self::from_watch`] to one Ready health
/// generation. Authority is read from that watch on every install, retain,
/// and live check so a coalesced recovery cannot keep grants
/// issued under a prior generation.
#[derive(Debug)]
pub struct SessionLeaseGrants {
    tenant: TenantAccount,
    capacity: NonZeroUsize,
    authority: GrantAuthority,
    backend: Option<watch::Receiver<()>>,
    inner: Mutex<GrantsState>,
}

#[derive(Debug)]
enum GrantAuthority {
    /// Test-only fixed catch-up watermark. Manual advancement stays off the
    /// production path so issuance cannot race an asynchronous forwarder.
    #[cfg(test)]
    Fixed,
    /// Single healthy generation of a series-bound invalidation watch.
    Watch {
        receiver: SessionInvalidationReceiver,
        health_generation: u64,
    },
}

#[derive(Debug)]
struct GrantsState {
    slots: HashMap<SessionLeaseScope, watch::Sender<u64>>,
    /// Fixed-path watermark only. Watch-backed grants read the receiver.
    #[cfg(test)]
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
    authority: GrantAuthority,
    backend: Option<watch::Receiver<()>>,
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
            Err(_) => return Err(SessionLeaseNotGranted::Withdrawn),
            Ok(true) => return Err(SessionLeaseNotGranted::InvalidationRevision),
            Ok(false) => {}
        }
        if self
            .backend
            .as_ref()
            .is_some_and(|live| !matches!(live.has_changed(), Ok(false)))
        {
            return Err(SessionLeaseNotGranted::Withdrawn);
        }
        self.verify_watch_live()
    }

    pub async fn withdrawn(&self) {
        let Some(mut backend) = self.backend.clone() else {
            return self.grant_withdrawn().await;
        };
        tokio::select! {
            _ = backend.changed() => {}
            () = self.grant_withdrawn() => {}
        }
    }

    async fn grant_withdrawn(&self) {
        let mut generation = self.generation.clone();
        match &self.authority {
            #[cfg(test)]
            GrantAuthority::Fixed => {
                tokio::select! {
                    _ = generation.changed() => {}
                    () = tokio::time::sleep_until(self.deadline.into()) => {}
                }
            }
            GrantAuthority::Watch {
                receiver,
                health_generation,
            } => {
                let mut receiver = receiver.clone();
                let pinned = *health_generation;
                let revision = self.revision;
                tokio::select! {
                    _ = generation.changed() => {}
                    () = tokio::time::sleep_until(self.deadline.into()) => {}
                    () = async {
                        loop {
                            if watch_invalidates(&receiver, pinned, revision) {
                                return;
                            }
                            if receiver.changed().await.is_err() {
                                return;
                            }
                        }
                    } => {}
                }
            }
        }
    }

    fn verify_watch_live(&self) -> Result<(), SessionLeaseNotGranted> {
        match &self.authority {
            #[cfg(test)]
            GrantAuthority::Fixed => Ok(()),
            GrantAuthority::Watch {
                receiver,
                health_generation,
            } => match verify_bound_ready(receiver, *health_generation) {
                Ok(ready) if ready.advertised_revision() > self.revision => {
                    Err(SessionLeaseNotGranted::InvalidationRevision)
                }
                Ok(_) => Ok(()),
                Err(_) => Err(SessionLeaseNotGranted::Withdrawn),
            },
        }
    }
}

impl SessionLeaseGrants {
    /// The initial revision is the fixed catch-up boundary of the issuer's
    /// invalidation watch. Install grants only after custody reconciliation.
    ///
    /// Production issuers must use [`Self::from_watch`] so every retain and
    /// live check reads the watch directly.
    #[cfg(test)]
    pub fn new(tenant: TenantAccount, capacity: NonZeroUsize, initial_revision: u64) -> Self {
        Self {
            tenant,
            capacity,
            authority: GrantAuthority::Fixed,
            backend: None,
            inner: Mutex::new(GrantsState {
                slots: HashMap::new(),
                revision: initial_revision,
            }),
        }
    }

    /// Binds grants to one Ready health generation of a matching series watch.
    ///
    /// The instance stays usable only while that generation remains Ready.
    /// After watch loss, closure or any generation change, reconciliation
    /// must build a fresh grant set before installation or use.
    pub fn from_watch(
        tenant: TenantAccount,
        capacity: NonZeroUsize,
        receiver: SessionInvalidationReceiver,
    ) -> Result<Self, SessionLeaseAccessError> {
        if receiver.series() != &session_series(&tenant) {
            return Err(SessionLeaseAccessError::Tenant);
        }
        let ready = receiver.require_ready()?;
        Ok(Self {
            tenant,
            capacity,
            authority: GrantAuthority::Watch {
                receiver,
                health_generation: ready.health_generation(),
            },
            backend: None,
            inner: Mutex::new(GrantsState {
                slots: HashMap::new(),
                #[cfg(test)]
                revision: ready.advertised_revision(),
            }),
        })
    }

    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    /// Greater of the fixed catch-up boundary and the applied series watermark.
    ///
    /// Refuses when the bound watch is not Ready on the pinned generation, so
    /// callers never advertise an unverified high watermark.
    pub fn advertised_revision(&self) -> Result<u64, SessionLeaseAccessError> {
        Ok(self.require_authority()?.revision)
    }

    fn lock(&self) -> MutexGuard<'_, GrantsState> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Pin the original backend observation. A change or closure permanently
    /// withdraws these grants, including calls already inside custody.
    pub(crate) fn with_backend(mut self, backend: watch::Receiver<()>) -> Self {
        self.backend = Some(backend);
        self
    }

    fn require_authority(&self) -> Result<AuthoritySnapshot, SessionLeaseAccessError> {
        if self
            .backend
            .as_ref()
            .is_some_and(|live| !matches!(live.has_changed(), Ok(false)))
        {
            return Err(SessionLeaseAccessError::BackendWithdrawn);
        }
        match &self.authority {
            #[cfg(test)]
            GrantAuthority::Fixed => {
                let revision = self.lock().revision;
                Ok(AuthoritySnapshot {
                    revision,
                    live: GrantAuthority::Fixed,
                })
            }
            GrantAuthority::Watch {
                receiver,
                health_generation,
            } => {
                let ready = verify_bound_ready(receiver, *health_generation)?;
                Ok(AuthoritySnapshot {
                    revision: ready.advertised_revision(),
                    live: GrantAuthority::Watch {
                        receiver: receiver.clone(),
                        health_generation: *health_generation,
                    },
                })
            }
        }
    }

    pub fn install(&self, scope: SessionLeaseScope) -> Result<SessionLeaseGrantHandle, SessionLeaseAccessError> {
        if scope.tenant() != &self.tenant {
            return Err(SessionLeaseAccessError::Tenant);
        }
        let revision = self.require_authority()?.revision;
        let mut state = self.lock();
        if !state.slots.contains_key(&scope) && state.slots.len() >= self.capacity.get() {
            return Err(SessionLeaseAccessError::Capacity);
        }
        let (live, generation) = watch::channel(revision);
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

    /// Called by tests that drive a fixed invalidation watermark without a watch.
    #[cfg(test)]
    pub fn apply_invalidation(&self, revision: u64) {
        let mut state = self.lock();
        if revision > state.revision {
            state.revision = revision;
            for slot in state.slots.values() {
                slot.send_replace(revision);
            }
        }
    }

    /// Drop all live authorizations. Production recovery builds a fresh
    /// [`Self::from_watch`] after reconciliation instead of advancing manually.
    #[cfg(test)]
    pub fn withdraw_all(&self) {
        self.lock().slots.clear();
    }

    pub fn retain(
        &self,
        scope: &SessionLeaseScope,
        deadline: Instant,
    ) -> Result<LiveSessionLease, SessionLeaseNotGranted> {
        let authority = self
            .require_authority()
            .map_err(|_| SessionLeaseNotGranted::Withdrawn)?;
        let state = self.lock();
        if Instant::now() >= deadline {
            return Err(SessionLeaseNotGranted::Deadline);
        }
        let slot = state.slots.get(scope).ok_or(SessionLeaseNotGranted::Missing)?;
        Ok(LiveSessionLease {
            scope: scope.clone(),
            generation: slot.subscribe(),
            deadline,
            revision: authority.revision,
            authority: authority.live,
            backend: self.backend.clone(),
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

struct AuthoritySnapshot {
    revision: u64,
    live: GrantAuthority,
}

fn session_series(tenant: &TenantAccount) -> SeriesId {
    let tenant = TenantId::new(tenant.as_str())
        .unwrap_or_else(|_| unreachable!("TenantAccount is a validated account public key"));
    let store =
        StreamName::new(SESSION_EVENTS_STORE).unwrap_or_else(|_| unreachable!("SESSION_EVENTS is a valid stream name"));
    SeriesId::new(tenant, StoreName::from(store))
}

fn verify_bound_ready(
    receiver: &SessionInvalidationReceiver,
    health_generation: u64,
) -> Result<SessionInvalidationReady, SessionInvalidationDenied> {
    let ready = receiver.require_ready()?;
    if ready.health_generation() != health_generation {
        return Err(SessionInvalidationDenied::Unhealthy(
            trogon_key_custody::session_invalidation::SessionInvalidationUnhealthy::WatchLost,
        ));
    }
    Ok(ready)
}

fn watch_invalidates(receiver: &SessionInvalidationReceiver, health_generation: u64, revision: u64) -> bool {
    match verify_bound_ready(receiver, health_generation) {
        Ok(ready) => ready.advertised_revision() > revision,
        Err(_) => true,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SessionLeaseAccessError {
    #[error("Session backend readiness was withdrawn")]
    BackendWithdrawn,
    #[error("the Session grant belongs to another tenant")]
    Tenant,
    #[error("session lease grant capacity is exhausted")]
    Capacity,
    #[error("session lease grant handle does not name the live generation")]
    StaleHandle,
    #[error(transparent)]
    InvalidationWatch(#[from] SessionInvalidationDenied),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SessionLeaseNotGrantedError {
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

pub use SessionLeaseNotGrantedError as SessionLeaseNotGranted;
