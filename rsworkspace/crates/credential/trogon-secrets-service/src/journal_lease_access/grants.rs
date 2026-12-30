use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use tokio::sync::watch;
use trogon_key_custody::journal_generation::JournalStore;
use trogon_key_custody::journal_invalidation::{
    JournalInvalidationDenied, JournalInvalidationReady, JournalInvalidationReceiver,
};

use super::JournalLeaseScope;
use super::scope::journal_series;
use crate::TenantAccount;

/// Exact grants for one tenant's managed journal stream. Each install creates a
/// private channel. Closing it withdraws all retained leases for that grant.
///
/// The instance is bound to exactly one [`JournalStore`] at construction. A
/// sibling journal, `SESSION_EVENTS`, or any other store never installs or
/// retains here.
///
/// Production instances bind [`Self::from_watch`] to one Ready health
/// generation of the matching journal series. Authority is read from that watch
/// on every install, retain, and live check so a coalesced recovery cannot keep
/// grants issued under a prior generation. The receiver must already be scoped
/// to this tenant and store (for example by a journal invalidation watch).
#[derive(Debug)]
pub struct JournalLeaseGrants {
    tenant: TenantAccount,
    store: JournalStore,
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
        receiver: JournalInvalidationReceiver,
        health_generation: u64,
    },
}

#[derive(Debug)]
struct GrantsState {
    slots: HashMap<JournalLeaseScope, watch::Sender<u64>>,
    /// Fixed-path watermark only. Watch-backed grants read the receiver.
    #[cfg(test)]
    revision: u64,
}

/// Revocation authority for one install. Channel identity survives neither
/// replacement nor removal followed by reinstallation of the same scope.
#[derive(Debug)]
pub struct JournalLeaseGrantHandle {
    scope: JournalLeaseScope,
    generation: watch::Receiver<u64>,
}

impl JournalLeaseGrantHandle {
    pub fn scope(&self) -> &JournalLeaseScope {
        &self.scope
    }
}

/// Admission retained through custody and reply publication.
#[derive(Debug)]
pub struct LiveJournalLease {
    scope: JournalLeaseScope,
    generation: watch::Receiver<u64>,
    deadline: Instant,
    revision: u64,
    authority: GrantAuthority,
    backend: Option<watch::Receiver<()>>,
}

impl LiveJournalLease {
    pub fn scope(&self) -> &JournalLeaseScope {
        &self.scope
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    pub fn issuer_invalidation_revision(&self) -> u64 {
        self.revision
    }

    pub fn require_live(&self) -> Result<(), JournalLeaseNotGranted> {
        if Instant::now() >= self.deadline {
            return Err(JournalLeaseNotGranted::Deadline);
        }
        match self.generation.has_changed() {
            Err(_) => return Err(JournalLeaseNotGranted::Withdrawn),
            Ok(true) => return Err(JournalLeaseNotGranted::InvalidationRevision),
            Ok(false) => {}
        }
        if self
            .backend
            .as_ref()
            .is_some_and(|live| !matches!(live.has_changed(), Ok(false)))
        {
            return Err(JournalLeaseNotGranted::Withdrawn);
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

    fn verify_watch_live(&self) -> Result<(), JournalLeaseNotGranted> {
        match &self.authority {
            #[cfg(test)]
            GrantAuthority::Fixed => Ok(()),
            GrantAuthority::Watch {
                receiver,
                health_generation,
            } => match verify_bound_ready(receiver, *health_generation) {
                Ok(ready) if ready.advertised_revision() > self.revision => {
                    Err(JournalLeaseNotGranted::InvalidationRevision)
                }
                Ok(_) => Ok(()),
                Err(_) => Err(JournalLeaseNotGranted::Withdrawn),
            },
        }
    }
}

impl JournalLeaseGrants {
    /// The initial revision is the fixed catch-up boundary of the issuer's
    /// invalidation watch. Install grants only after custody reconciliation.
    ///
    /// Production issuers must use [`Self::from_watch`] so every retain and
    /// live check reads the watch directly.
    #[cfg(test)]
    pub fn new(tenant: TenantAccount, store: JournalStore, capacity: NonZeroUsize, initial_revision: u64) -> Self {
        Self {
            tenant,
            store,
            capacity,
            authority: GrantAuthority::Fixed,
            backend: None,
            inner: Mutex::new(GrantsState {
                slots: HashMap::new(),
                revision: initial_revision,
            }),
        }
    }

    /// Binds grants to one Ready health generation of a matching journal series watch.
    ///
    /// The instance stays usable only while that generation remains Ready and the
    /// receiver names this exact tenant and [`JournalStore`]. After watch loss,
    /// closure or any generation change, reconciliation must build a fresh grant
    /// set before installation or use. The backend observation must remain
    /// unchanged from successful reconciliation until the last reply.
    pub fn from_watch(
        tenant: TenantAccount,
        store: JournalStore,
        capacity: NonZeroUsize,
        receiver: JournalInvalidationReceiver,
        backend: watch::Receiver<()>,
    ) -> Result<Self, JournalLeaseAccessError> {
        if receiver.series() != &journal_series(&tenant, store) {
            return Err(JournalLeaseAccessError::Tenant);
        }
        let ready = receiver.require_ready()?;
        let grants = Self {
            tenant,
            store,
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
        }
        .with_backend(backend);
        grants.require_authority()?;
        Ok(grants)
    }

    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    pub fn store(&self) -> JournalStore {
        self.store
    }

    /// Greater of the fixed catch-up boundary and the applied series watermark.
    ///
    /// Refuses when the bound watch is not Ready on the pinned generation, so
    /// callers never advertise an unverified high watermark.
    pub fn advertised_revision(&self) -> Result<u64, JournalLeaseAccessError> {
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

    fn require_authority(&self) -> Result<AuthoritySnapshot, JournalLeaseAccessError> {
        if self
            .backend
            .as_ref()
            .is_some_and(|live| !matches!(live.has_changed(), Ok(false)))
        {
            return Err(JournalLeaseAccessError::BackendWithdrawn);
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

    pub fn install(&self, scope: JournalLeaseScope) -> Result<JournalLeaseGrantHandle, JournalLeaseAccessError> {
        if scope.tenant() != &self.tenant || scope.store() != self.store {
            return Err(JournalLeaseAccessError::Tenant);
        }
        let revision = self.require_authority()?.revision;
        let mut state = self.lock();
        if !state.slots.contains_key(&scope) && state.slots.len() >= self.capacity.get() {
            return Err(JournalLeaseAccessError::Capacity);
        }
        let (live, generation) = watch::channel(revision);
        state.slots.insert(scope.clone(), live);
        Ok(JournalLeaseGrantHandle { scope, generation })
    }

    pub fn withdraw(&self, handle: JournalLeaseGrantHandle) -> Result<(), JournalLeaseAccessError> {
        let mut state = self.lock();
        if !state
            .slots
            .get(&handle.scope)
            .is_some_and(|slot| slot.subscribe().same_channel(&handle.generation))
        {
            return Err(JournalLeaseAccessError::StaleHandle);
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
        scope: &JournalLeaseScope,
        deadline: Instant,
    ) -> Result<LiveJournalLease, JournalLeaseNotGranted> {
        if scope.tenant() != &self.tenant || scope.store() != self.store {
            return Err(JournalLeaseNotGranted::Missing);
        }
        let authority = self
            .require_authority()
            .map_err(|_| JournalLeaseNotGranted::Withdrawn)?;
        let state = self.lock();
        if Instant::now() >= deadline {
            return Err(JournalLeaseNotGranted::Deadline);
        }
        let slot = state.slots.get(scope).ok_or(JournalLeaseNotGranted::Missing)?;
        Ok(LiveJournalLease {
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
    ) -> Result<LiveJournalLease, JournalLeaseNotGranted> {
        let scope = JournalLeaseScope::parse(subject).map_err(|_| JournalLeaseNotGranted::Subject)?;
        self.retain(&scope, deadline)
    }
}

struct AuthoritySnapshot {
    revision: u64,
    live: GrantAuthority,
}

fn verify_bound_ready(
    receiver: &JournalInvalidationReceiver,
    health_generation: u64,
) -> Result<JournalInvalidationReady, JournalInvalidationDenied> {
    let ready = receiver.require_ready()?;
    if ready.health_generation() != health_generation {
        return Err(JournalInvalidationDenied::Unhealthy(
            trogon_key_custody::journal_invalidation::JournalInvalidationUnhealthy::WatchLost,
        ));
    }
    Ok(ready)
}

fn watch_invalidates(receiver: &JournalInvalidationReceiver, health_generation: u64, revision: u64) -> bool {
    match verify_bound_ready(receiver, health_generation) {
        Ok(ready) => ready.advertised_revision() > revision,
        Err(_) => true,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum JournalLeaseAccessError {
    #[error("journal backend readiness was withdrawn")]
    BackendWithdrawn,
    #[error("the journal grant belongs to another tenant or store")]
    Tenant,
    #[error("journal lease grant capacity is exhausted")]
    Capacity,
    #[error("journal lease grant handle does not name the live generation")]
    StaleHandle,
    #[error(transparent)]
    InvalidationWatch(#[from] JournalInvalidationDenied),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum JournalLeaseNotGrantedError {
    #[error("journal lease subject is not an exact managed provider-journal lease scope")]
    Subject,
    #[error("journal lease scope has no live grant")]
    Missing,
    #[error("journal lease grant was withdrawn or replaced")]
    Withdrawn,
    #[error("journal lease deadline has passed")]
    Deadline,
    #[error("journal lease invalidation revision lags the series watermark")]
    InvalidationRevision,
}

pub use JournalLeaseNotGrantedError as JournalLeaseNotGranted;
