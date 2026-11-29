//! Where a subscription sign-in is kept, and who may change it.

use std::sync::Arc;

use trogonai_harness_host::private_state::{
    DurableError, FileKind, HostFailureError, LeafName, LockError, PrivateDirHandle, PrivateFileLock, PrivateStore,
    Stat,
};
use trogonai_harness_host::{CancelToken, Clock, Timer, Tracer, trace_log};
use trogonai_harness_types::CredentialAccountId;

use crate::store_types::{DeleteOutcome, MUTATION_LOCK_WAIT, StoreError};
use crate::subscription_session::{MAX_AUTH_FILE_BYTES, SubscriptionSession};

mod constants;
use constants::TRACE_SCOPE;

/// A subscription session file in the profile directory.
pub struct SubscriptionSessionStore {
    home: PrivateStore,
    profile: LeafName,
    auth_file: &'static str,
    lock_file: &'static str,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    tracer: Tracer,
    label: &'static str,
}

impl std::fmt::Debug for SubscriptionSessionStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubscriptionSessionStore")
            .field("auth_file", &self.auth_file)
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

impl SubscriptionSessionStore {
    /// The store under an already-open home directory.
    #[must_use]
    pub fn new(
        home: PrivateStore,
        auth_file: &'static str,
        lock_file: &'static str,
        label: &'static str,
        clock: Arc<dyn Clock>,
        timer: Arc<dyn Timer>,
    ) -> Self {
        Self {
            profile: home.profile_directory(),
            home,
            auth_file,
            lock_file,
            clock,
            timer,
            tracer: Tracer::disabled(),
            label,
        }
    }

    /// Selects a profile beneath the already-open parent directory.
    #[must_use]
    pub fn with_profile_directory(mut self, profile: LeafName) -> Self {
        self.profile = profile;
        self
    }

    /// The same store, recording what it does.
    #[must_use]
    pub fn with_tracer(mut self, tracer: Tracer) -> Self {
        self.tracer = tracer;
        self
    }

    /// The stored session, or nothing at all.
    pub async fn read(&self) -> Option<SubscriptionSession> {
        let profile = match self.home.handle().open_child_dir(&self.profile).await {
            Ok(Some(profile)) => profile,
            Ok(None) => return None,
            Err(failure) => {
                self.trace_load("open_profile", failure.name());
                return None;
            }
        };
        self.read_from(profile.as_ref()).await.ok().flatten()
    }

    /// Takes the session lock, creating the profile directory if it is new.
    pub async fn begin(&self, cancel: &CancelToken) -> Result<SubscriptionSessionMutation<'_>, StoreError> {
        let profile = self.home.child(&self.profile).await.map_err(StoreError::Profile)?;
        self.lock(profile, cancel).await
    }

    /// Takes the session lock, creating nothing.
    pub async fn begin_existing(
        &self,
        cancel: &CancelToken,
    ) -> Result<Option<SubscriptionSessionMutation<'_>>, StoreError> {
        let Some(profile) = self
            .home
            .existing_child(&self.profile)
            .await
            .map_err(StoreError::Profile)?
        else {
            return Ok(None);
        };
        self.lock(profile, cancel).await.map(Some)
    }

    async fn read_from(&self, profile: &dyn PrivateDirHandle) -> Result<Option<SubscriptionSession>, HostFailureError> {
        let auth_file = LeafName::new(self.auth_file).map_err(|_| HostFailureError::WrongKind)?;
        let Some(file) = profile.open_child_file(&auth_file).await.inspect_err(|failure| {
            self.trace_load("open_file", failure.name());
        })?
        else {
            return Ok(None);
        };

        let stat = file.stat().await.inspect_err(|failure| {
            self.trace_load("stat", failure.name());
        })?;
        if !readable_only_by_its_owner(stat) {
            self.trace_load("permissions", "InsecureAuthFile");
            return Ok(None);
        }

        let bytes = file.read_all(MAX_AUTH_FILE_BYTES).await.inspect_err(|failure| {
            self.trace_load("read", failure.name());
        })?;
        match SubscriptionSession::parse(&bytes) {
            Ok(session) => Ok(Some(session)),
            Err(error) => {
                self.trace_load("parse", error.name());
                Ok(None)
            }
        }
    }

    async fn lock(
        &self,
        profile: PrivateStore,
        cancel: &CancelToken,
    ) -> Result<SubscriptionSessionMutation<'_>, StoreError> {
        let lock_file = LeafName::new(self.lock_file)
            .map_err(|_| StoreError::Locked(LockError::Unavailable(DurableError::PathUnsafe)))?;
        let lock = profile
            .lock(
                &lock_file,
                MUTATION_LOCK_WAIT,
                self.clock.as_ref(),
                self.timer.as_ref(),
                cancel,
            )
            .await
            .map_err(StoreError::Locked)?;
        Ok(SubscriptionSessionMutation {
            store: self,
            profile,
            _lock: lock,
        })
    }

    fn trace_load(&self, step: &str, error: &str) {
        trace_log!(
            self.tracer,
            TRACE_SCOPE,
            "{label} session load failed step={step} err={error}",
            label = self.label
        );
    }
}

/// The right to change a stored subscription session.
pub struct SubscriptionSessionMutation<'store> {
    store: &'store SubscriptionSessionStore,
    profile: PrivateStore,
    _lock: PrivateFileLock,
}

impl std::fmt::Debug for SubscriptionSessionMutation<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SubscriptionSessionMutation")
    }
}

impl SubscriptionSessionMutation<'_> {
    /// The session as it is stored right now.
    pub async fn load(&self) -> Result<Option<SubscriptionSession>, StoreError> {
        self.store
            .read_from(self.profile.handle().as_ref())
            .await
            .map_err(StoreError::Unreadable)
    }

    /// Replaces the stored session, all of it or none of it.
    pub async fn save(&self, session: &SubscriptionSession) -> Result<(), StoreError> {
        CredentialAccountId::parse(&session.account_id).map_err(StoreError::InvalidAccountId)?;
        let record = session.encode();
        let auth_file =
            LeafName::new(self.store.auth_file).map_err(|_| StoreError::NotSaved(DurableError::PathUnsafe))?;
        self.profile
            .replace(&auth_file, record.expose())
            .await
            .map_err(StoreError::NotSaved)
    }

    /// Removes the stored session.
    pub async fn delete(&self) -> Result<DeleteOutcome, StoreError> {
        let directory = self.profile.handle();
        let auth_file =
            LeafName::new(self.store.auth_file).map_err(|_| StoreError::NotRemoved(HostFailureError::WrongKind))?;
        match directory.remove_child(&auth_file).await {
            Ok(()) => {}
            Err(HostFailureError::NotFound) => return Ok(DeleteOutcome::Missing),
            Err(failure) => return Err(StoreError::NotRemoved(failure)),
        }
        if directory.sync().await.is_err() {
            return Ok(DeleteOutcome::DeletedNotDurable);
        }
        Ok(DeleteOutcome::Deleted)
    }
}

fn readable_only_by_its_owner(stat: Stat) -> bool {
    matches!(stat.kind, FileKind::File) && stat.mode.bits() & 0o077 == 0
}

#[cfg(test)]
mod tests;
