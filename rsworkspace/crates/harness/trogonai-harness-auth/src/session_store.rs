//! Where the signed-in session is kept, and who is allowed to change it.

use std::sync::Arc;

use trogonai_harness_host::private_state::{
    DurableError, FileKind, HostFailureError, LeafName, LockError, PrivateDirHandle, PrivateFileLock, PrivateStore,
    Stat,
};
use trogonai_harness_host::{CancelToken, Clock, Timer, Tracer, trace_log};
use trogonai_harness_types::Profile;

use crate::session::{MAX_AUTH_FILE_BYTES, Session};
pub use crate::store_types::{DeleteOutcome, MUTATION_LOCK_WAIT, StoreError};

mod constants;
use constants::{LOCK_FILE_NAME, TRACE_SCOPE};

/// The stored session, in the profile directory of one person's home.
///
/// Resolving `HOME` and opening it are not steps of a load here, because the
/// store cannot be built without the open directory. Whoever assembles the host
/// does that once, rather than every read answering for it again.
pub struct SessionStore {
    home: PrivateStore,
    profile: LeafName,
    auth_file: &'static str,
    lock_file: &'static str,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    tracer: Tracer,
}

impl std::fmt::Debug for SessionStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionStore")
            .field("profile", &self.profile)
            .field("auth_file", &self.auth_file)
            .finish_non_exhaustive()
    }
}

impl SessionStore {
    /// The store under an already-open home directory.
    #[must_use]
    pub fn new(home: PrivateStore, clock: Arc<dyn Clock>, timer: Arc<dyn Timer>) -> Self {
        Self {
            profile: home.profile_directory(),
            home,
            auth_file: Profile::AUTH_FILE,
            lock_file: LOCK_FILE_NAME,
            clock,
            timer,
            tracer: Tracer::disabled(),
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

    /// A subscription session store beside the trogonai-login session, on the same home.
    #[must_use]
    pub fn subscription_store(
        &self,
        auth_file: &'static str,
        lock_file: &'static str,
        label: &'static str,
    ) -> crate::subscription_session_store::SubscriptionSessionStore {
        crate::subscription_session_store::SubscriptionSessionStore::new(
            self.home.clone(),
            auth_file,
            lock_file,
            label,
            Arc::clone(&self.clock),
            Arc::clone(&self.timer),
        )
        .with_profile_directory(self.profile.clone())
    }

    /// The stored session, or nothing at all.
    ///
    /// Every failure answers "not signed in", because that is the only thing a
    /// caller can do about a session file it cannot read, and the step that
    /// failed is recorded instead of returned.
    pub async fn read(&self) -> Option<Session> {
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
    ///
    /// # Errors
    ///
    /// [`StoreError::Profile`] when the directory cannot be made private,
    /// [`StoreError::Locked`] when another runtime holds the lock.
    pub async fn begin(&self, cancel: &CancelToken) -> Result<SessionMutation<'_>, StoreError> {
        let profile = self.home.child(&self.profile).await.map_err(StoreError::Profile)?;
        self.lock(profile, cancel).await
    }

    /// Takes the session lock, creating nothing.
    ///
    /// `None` means there is no profile directory, so there is no session to
    /// change and making one to discover that would write on a read.
    ///
    /// # Errors
    ///
    /// As [`Self::begin`].
    pub async fn begin_existing(&self, cancel: &CancelToken) -> Result<Option<SessionMutation<'_>>, StoreError> {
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

    /// Stores a session, taking the lock for as long as the write takes.
    ///
    /// # Errors
    ///
    /// As [`Self::begin`], plus [`StoreError::NotSaved`].
    pub async fn save_new(&self, session: &Session, cancel: &CancelToken) -> Result<(), StoreError> {
        self.begin(cancel).await?.save(session).await
    }

    /// Reads the auth file in an open profile directory.
    ///
    /// Here the failure is always returned and the two callers differ in what they do with it,
    /// which is the same two behaviors without a parameter that decides between them.
    async fn read_from(&self, profile: &dyn PrivateDirHandle) -> Result<Option<Session>, HostFailureError> {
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
        match Session::parse(&bytes) {
            Ok(session) => Ok(Some(session)),
            Err(error) => {
                self.trace_load("parse", error.name());
                Ok(None)
            }
        }
    }

    /// Takes the lock in a profile directory that is already private.
    async fn lock(&self, profile: PrivateStore, cancel: &CancelToken) -> Result<SessionMutation<'_>, StoreError> {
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
        Ok(SessionMutation {
            store: self,
            profile,
            _lock: lock,
        })
    }

    fn trace_load(&self, step: &str, error: &str) {
        trace_log!(self.tracer, TRACE_SCOPE, "session load failed step={step} err={error}");
    }
}

/// The right to change the stored session, held for as long as this is.
///
/// Dropping it releases the lock.
pub struct SessionMutation<'store> {
    store: &'store SessionStore,
    profile: PrivateStore,
    _lock: PrivateFileLock,
}

impl std::fmt::Debug for SessionMutation<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SessionMutation")
    }
}

impl SessionMutation<'_> {
    /// The session as it is stored right now.
    ///
    /// # Errors
    ///
    /// [`StoreError::Unreadable`] when the file is there and cannot be read. A
    /// file that is not a session, or one anybody could read, answers `None`:
    /// there is nothing to renew and the caller signs in again.
    pub async fn load(&self) -> Result<Option<Session>, StoreError> {
        self.store
            .read_from(self.profile.handle().as_ref())
            .await
            .map_err(StoreError::Unreadable)
    }

    /// Replaces the stored session, all of it or none of it.
    ///
    /// # Errors
    ///
    /// [`StoreError::NotSaved`], whose [`DurableError`] says whether the old
    /// session is still stored or the new one is stored but unconfirmed.
    pub async fn save(&self, session: &Session) -> Result<(), StoreError> {
        let record = session.encode();
        let auth_file =
            LeafName::new(self.store.auth_file).map_err(|_| StoreError::NotSaved(DurableError::PathUnsafe))?;
        self.profile
            .replace(&auth_file, record.expose())
            .await
            .map_err(StoreError::NotSaved)
    }

    /// Removes the stored session.
    ///
    /// # Errors
    ///
    /// [`StoreError::NotRemoved`] when the file is there and stays there.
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

    /// Releases the lock now rather than at the end of the scope.
    pub fn release(self) {
        drop(self);
    }
}

/// Whether this is a file nobody but its owner can read.
fn readable_only_by_its_owner(stat: Stat) -> bool {
    matches!(stat.kind, FileKind::File) && stat.mode.bits() & 0o077 == 0
}

#[cfg(test)]
mod tests;
