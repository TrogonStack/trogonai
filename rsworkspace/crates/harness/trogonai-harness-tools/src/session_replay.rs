//! Command replay spools kept among a session's own managed children.
//!
//! A shell result names its saved output by the spool's handle, and
//! `read_tool_result` opens that handle among the same session's children. A
//! spool kept anywhere else names something the model cannot read back.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_host::{Entropy, PrivateDirHandle};
use trogonai_harness_session::NativeWritableSession;
use trogonai_harness_session::child_store::{ChildStoreError, ManagedFile, ManagedName, Mode, SessionChildCapability};
use trogonai_harness_session::writable::ChildCapabilityUnavailableError;
use trogonai_harness_tooling::command_replay::{ReplaySpoolFile, ReplaySpoolStore, SPOOL_SUFFIX, SpoolError};
use trogonai_harness_types::ArtifactHandle;

mod constants;
pub(crate) use constants::NAME_PREFIX;
use constants::{KIND, NONCE_BYTES};

/// The session a spool belongs to.
#[derive(Clone)]
struct ReplayOwner {
    directory: Arc<dyn PrivateDirHandle>,
    display_path: String,
}

impl ReplayOwner {
    fn of_session(session: &mut NativeWritableSession) -> Result<Self, ChildCapabilityUnavailableError> {
        let display_path = session.child_capability()?.display_session_path().to_owned();
        Ok(Self {
            directory: Arc::clone(session.store().handle()),
            display_path,
        })
    }

    async fn capability(&self, mode: Mode) -> Result<SessionChildCapability, SpoolError> {
        SessionChildCapability::init(Arc::clone(&self.directory), self.display_path.clone(), mode)
            .await
            .map_err(spool_error)
    }
}

/// Where a new spool's session comes from.
enum OwnerSource {
    /// Whichever session is open when the spool is created.
    Following(Arc<Mutex<Option<NativeWritableSession>>>),
    /// One session, named up front.
    Fixed(ReplayOwner),
}

impl OwnerSource {
    fn current(&self) -> Result<ReplayOwner, SpoolError> {
        let writable = match self {
            Self::Fixed(owner) => return Ok(owner.clone()),
            Self::Following(writable) => writable,
        };
        let mut writable = writable.lock().map_err(|_| refused("writable session lock poisoned"))?;
        let writable = writable
            .as_mut()
            .ok_or_else(|| refused("session replay requires its writable owner"))?;
        ReplayOwner::of_session(writable).map_err(refused)
    }
}

/// Keeps each command's replay spool among the children of the session that ran it.
///
/// A spool stays with the session it was created in, even after a later spool
/// lands in another: each handle remembers its owner, and a handle this store
/// never created is refused rather than looked up in whichever session is open.
pub struct SessionReplayStore {
    source: OwnerSource,
    entropy: Arc<dyn Entropy>,
    owners: Mutex<HashMap<ArtifactHandle, ReplayOwner>>,
}

impl std::fmt::Debug for SessionReplayStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionReplayStore").finish_non_exhaustive()
    }
}

impl SessionReplayStore {
    /// Keeps spools in whichever session `writable` holds when each one is created.
    ///
    /// With no session open, creating a spool is refused, and the command's
    /// output is simply not saved.
    #[must_use]
    pub fn following(writable: Arc<Mutex<Option<NativeWritableSession>>>, entropy: Arc<dyn Entropy>) -> Self {
        Self::from_source(OwnerSource::Following(writable), entropy)
    }

    /// Keeps spools among the children of `session`, even after another one is open.
    ///
    /// # Errors
    ///
    /// [`ChildCapabilityUnavailableError`] when `session` keeps nothing beside its log.
    pub fn in_session(
        session: &mut NativeWritableSession,
        entropy: Arc<dyn Entropy>,
    ) -> Result<Self, ChildCapabilityUnavailableError> {
        Ok(Self::from_source(
            OwnerSource::Fixed(ReplayOwner::of_session(session)?),
            entropy,
        ))
    }

    /// Keeps spools among the children of the session kept in `session_dir`.
    #[cfg(test)]
    pub(crate) fn of(
        session_dir: Arc<dyn PrivateDirHandle>,
        display_session_path: impl Into<String>,
        entropy: Arc<dyn Entropy>,
    ) -> Self {
        Self::from_source(
            OwnerSource::Fixed(ReplayOwner {
                directory: session_dir,
                display_path: display_session_path.into(),
            }),
            entropy,
        )
    }

    fn from_source(source: OwnerSource, entropy: Arc<dyn Entropy>) -> Self {
        Self {
            source,
            entropy,
            owners: Mutex::new(HashMap::new()),
        }
    }

    fn owner(&self, handle: &ArtifactHandle) -> Result<ReplayOwner, SpoolError> {
        self.owners()?
            .get(handle)
            .cloned()
            .ok_or_else(|| refused("replay descriptor has no captured session owner"))
    }

    fn owners(&self) -> Result<std::sync::MutexGuard<'_, HashMap<ArtifactHandle, ReplayOwner>>, SpoolError> {
        self.owners.lock().map_err(|_| refused("replay owner lock poisoned"))
    }
}

fn refused(error: impl ToString) -> SpoolError {
    SpoolError::Refused(error.to_string())
}

fn spool_error(error: ChildStoreError) -> SpoolError {
    match error {
        ChildStoreError::AlreadyExists => SpoolError::AlreadyExists,
        ChildStoreError::NotFound => SpoolError::NotFound,
        error => refused(error),
    }
}

fn spool_name(handle: &ArtifactHandle) -> Result<ManagedName, SpoolError> {
    ManagedName::new(handle.as_str()).map_err(spool_error)
}

struct SessionReplayFile(ManagedFile);

#[async_trait]
impl ReplaySpoolFile for SessionReplayFile {
    async fn write_all(&mut self, bytes: &[u8]) -> Result<(), SpoolError> {
        self.0.write_all(bytes).await.map_err(spool_error)
    }

    async fn sync(&mut self) -> Result<(), SpoolError> {
        self.0.sync().await.map_err(spool_error)
    }

    async fn size_bytes(&mut self) -> Result<usize, SpoolError> {
        let size = self.0.handle().stat().await.map_err(refused)?.size;
        usize::try_from(size).map_err(refused)
    }

    async fn read_range(&mut self, offset: usize, len: usize) -> Result<Vec<u8>, SpoolError> {
        self.0
            .read_range(u64::try_from(offset).map_err(refused)?, len)
            .await
            .map_err(spool_error)
    }
}

#[async_trait]
impl ReplaySpoolStore for SessionReplayStore {
    async fn create_spool(&self) -> Result<(ArtifactHandle, Box<dyn ReplaySpoolFile>), SpoolError> {
        let owner = self.source.current()?;
        let mut capability = owner.capability(Mode::Writable).await?;
        let mut nonce = [0; NONCE_BYTES];
        self.entropy.fill(&mut nonce);
        let name = format!(
            "{NAME_PREFIX}{}{SPOOL_SUFFIX}",
            trogonai_harness_types::hex::encode(&nonce)
        );
        let handle = ArtifactHandle::new(name, SPOOL_SUFFIX).map_err(refused)?;
        let file = capability
            .create_exclusive_file(KIND, &spool_name(&handle)?)
            .await
            .map_err(spool_error)?;
        self.owners()?.insert(handle.clone(), owner);
        Ok((handle, Box::new(SessionReplayFile(file))))
    }

    async fn open_spool(&self, handle: &ArtifactHandle) -> Result<Box<dyn ReplaySpoolFile>, SpoolError> {
        let mut capability = self.owner(handle)?.capability(Mode::ReadOnly).await?;
        let file = capability
            .open_file_read_only(KIND, &spool_name(handle)?)
            .await
            .map_err(spool_error)?;
        Ok(Box::new(SessionReplayFile(file)))
    }

    async fn rename(&self, from: &ArtifactHandle, to: &ArtifactHandle) -> Result<(), SpoolError> {
        let owner = self.owner(from)?;
        let mut capability = owner.capability(Mode::Writable).await?;
        let result = capability.rename(KIND, &spool_name(from)?, &spool_name(to)?).await;
        if result.is_ok() || matches!(result, Err(ChildStoreError::CommitIndeterminate)) {
            let mut owners = self.owners()?;
            owners.insert(to.clone(), owner);
            if result.is_ok() {
                owners.remove(from);
            }
        }
        result.map_err(spool_error)
    }

    async fn delete(&self, handle: &ArtifactHandle) -> Result<(), SpoolError> {
        let mut capability = self.owner(handle)?.capability(Mode::Writable).await?;
        capability
            .delete(KIND, &spool_name(handle)?)
            .await
            .map_err(spool_error)?;
        self.owners()?.remove(handle);
        Ok(())
    }

    async fn has_indeterminate_entry(&self, handle: &ArtifactHandle) -> bool {
        let Ok(owner) = self.owner(handle) else {
            return false;
        };
        let Ok(mut capability) = owner.capability(Mode::ReadOnly).await else {
            return false;
        };
        let Ok(name) = spool_name(handle) else {
            return false;
        };
        capability.stat(KIND, &name).await.is_ok()
    }
}

#[cfg(test)]
mod tests;
