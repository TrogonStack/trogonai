//! Where MCP OAuth credentials are kept, and who is allowed to change them.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use serde::Serialize;
use sha2::{Digest as _, Sha256};
use trogonai_harness_host::private_state::{
    DurableError, HostFailureError, LeafName, LockError, PrivateFileLock, PrivateStore,
};
use trogonai_harness_host::{CancelToken, Clock, SecretError, SecretStore, Timer};
use trogonai_harness_types::{Credential, Profile};

use crate::auth::canonical_resource;
use crate::credentials::Credentials;
use crate::endpoint::EndpointError;

mod constants;
use constants::{LOCK_FILE_NAME, SCHEMA_VERSION, SERIALIZE_CANNOT_FAIL};
pub use constants::{MAX_STORE_BYTES, MUTATION_LOCK_WAIT};

#[derive(Debug, Default)]
enum PublicationState {
    #[default]
    Open,
    Writing,
    Retiring,
    Retired,
}

#[derive(Debug, Default)]
struct PublicationOwner {
    state: Mutex<PublicationState>,
    settled: Condvar,
    retiring: Arc<AtomicBool>,
}

/// Serializes durable credential publication with its runtime's retirement.
#[derive(Clone, Debug, Default)]
pub struct CredentialPublication(Arc<PublicationOwner>);

impl CredentialPublication {
    /// Revokes pending saves and waits for any admitted durable mutation.
    ///
    /// Browser waits and advisory-lock waits do not hold a publication permit.
    /// An admitted file/keychain mutation finishes before retirement is signalled.
    pub fn retire(&self) {
        let mut state = self.0.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            match *state {
                PublicationState::Open => *state = PublicationState::Retired,
                PublicationState::Writing => *state = PublicationState::Retiring,
                PublicationState::Retiring => {
                    state = self
                        .0
                        .settled
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                PublicationState::Retired => {
                    self.0.retiring.store(true, Ordering::Release);
                    return;
                }
            }
        }
    }

    pub(crate) fn retirement_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0.retiring)
    }

    fn acquire(&self) -> Result<CredentialPublicationPermit<'_>, StoreError> {
        let mut state = self.0.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            match *state {
                PublicationState::Open => {
                    if self.0.retiring.load(Ordering::Acquire) {
                        return Err(StoreError::Cancelled);
                    }
                    *state = PublicationState::Writing;
                    return Ok(CredentialPublicationPermit(self));
                }
                PublicationState::Writing => {
                    state = self
                        .0
                        .settled
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                PublicationState::Retiring | PublicationState::Retired => {
                    return Err(StoreError::Cancelled);
                }
            }
        }
    }
}

struct CredentialPublicationPermit<'owner>(&'owner CredentialPublication);

impl Drop for CredentialPublicationPermit<'_> {
    fn drop(&mut self) {
        let mut state = self.0.0.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *state = match *state {
            PublicationState::Writing => PublicationState::Open,
            PublicationState::Retiring => PublicationState::Retired,
            PublicationState::Open | PublicationState::Retired => {
                unreachable!("only an admitted writer owns a permit")
            }
        };
        self.0.0.settled.notify_all();
    }
}

/// Where the store is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageBackend {
    /// A private file in the profile directory.
    ProfileFile,
    /// The host's own credential store.
    Keychain,
}

impl StorageBackend {
    /// Where a host with this credential store keeps MCP credentials.
    ///
    /// Both questions are the one question a [`SecretStore`] already answers about itself.
    #[must_use]
    pub fn of(secrets: &dyn SecretStore) -> Self {
        if secrets.is_disabled() {
            Self::ProfileFile
        } else {
            Self::Keychain
        }
    }
}

/// What a read of the store has to do before it can answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadDecision {
    /// Read the profile file, which is where this host keeps the store.
    UseProfileFile,
    /// Move a profile file left by an older runtime into the keychain, then read it.
    MigrateProfileFile,
    /// Read the keychain.
    ReadKeychain,
}

/// What a read has to do, given where the store lives and what is on disk.
const fn read_decision(backend: StorageBackend, profile_file_present: bool) -> ReadDecision {
    match backend {
        StorageBackend::ProfileFile => ReadDecision::UseProfileFile,
        StorageBackend::Keychain if profile_file_present => ReadDecision::MigrateProfileFile,
        StorageBackend::Keychain => ReadDecision::ReadKeychain,
    }
}

/// Whether a server has a credential stored for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Nothing is stored.
    Missing,
    /// A credential is stored.
    Authenticated,
}

/// What removing credentials came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    /// How many stored entries were removed.
    pub removed: usize,
    /// The credentials those entries held, still valid at their issuers until
    /// somebody revokes them.
    pub credentials: Vec<Credentials>,
    /// How many unreadable entries were dropped while rewriting the store.
    pub repaired_entries: usize,
    /// Whether the removal will survive a crash.
    ///
    /// Here it says what actually happened: a store emptied by removing its file is only gone
    /// once the directory holding the name has been flushed, and signing out of a server is
    /// something a person should be able to rely on.
    pub durable: bool,
}

impl Removal {
    /// There was nothing to remove and nothing to repair.
    pub const NOTHING: Self = Self {
        removed: 0,
        credentials: Vec::new(),
        repaired_entries: 0,
        durable: true,
    };
}

/// What storing a credential came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveResult {
    /// How many unreadable entries were dropped while rewriting the store.
    pub repaired_entries: usize,
}

/// One server's credential, as it sits in the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCredential {
    /// The configured server the credential belongs to.
    pub server_identity: String,
    /// The credential itself.
    pub credentials: Credentials,
}

impl StoredCredential {
    /// Whether this entry is the same credential as one being saved.
    ///
    /// Server, endpoint, resource and issuer together: the same server
    /// configured against a different issuer is a different credential, and
    /// replacing one with the other would sign the person out of the first.
    fn is_same_as(&self, server_identity: &str, credentials: &Credentials) -> bool {
        self.server_identity == server_identity
            && self.credentials.endpoint == credentials.endpoint
            && self.credentials.resource == credentials.resource
            && self.credentials.issuer == credentials.issuer
    }
}

/// The credential a caller is asking the store for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CredentialQuery<'query> {
    /// The configured server whose credential is wanted.
    pub server_identity: &'query str,
    /// The endpoint it was obtained for, in whatever spelling the caller has.
    pub endpoint: &'query str,
    /// The resource the configuration pins, when it pins one.
    pub resource: Option<&'query str>,
    /// The issuer the configuration pins, when it pins one.
    pub issuer: Option<&'query str>,
}

struct CanonicalQuery<'query> {
    server_identity: &'query str,
    endpoint: String,
    resource: Option<String>,
    issuer: Option<&'query str>,
}

impl<'query> CanonicalQuery<'query> {
    fn new(wanted: CredentialQuery<'query>) -> Result<Self, EndpointError> {
        Ok(Self {
            server_identity: wanted.server_identity,
            endpoint: canonical_resource(wanted.endpoint)?,
            resource: wanted.resource.map(canonical_resource).transpose()?,
            issuer: wanted.issuer,
        })
    }
}

/// Canonical identity shared by every process renewing the same login.
struct LoginIdentity {
    server: String,
    endpoint: String,
    resource: String,
    issuer: String,
}

impl LoginIdentity {
    fn new(server: &str, credentials: &Credentials) -> Result<Self, EndpointError> {
        Ok(Self {
            server: server.to_owned(),
            endpoint: canonical_resource(&credentials.endpoint)?,
            resource: canonical_resource(&credentials.resource)?,
            issuer: credentials.issuer.clone(),
        })
    }

    fn lock_name(&self) -> LeafName {
        identity_file("refresh", &[&self.server, &self.endpoint, &self.resource, &self.issuer])
    }
}

#[expect(
    clippy::expect_used,
    reason = "a fixed purpose, a dash and a hex digest form one path component, which LeafName always accepts"
)]
fn identity_file(purpose: &str, parts: &[&str]) -> LeafName {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part.as_bytes());
    }
    let hex = trogonai_harness_types::hex::encode(&digest.finalize());
    LeafName::new(format!("{purpose}-{hex}.lock")).expect("a digest is a leaf name")
}

#[derive(PartialEq, Eq)]
pub(crate) struct RefreshSnapshot {
    pub(crate) credentials: Option<Credentials>,
    logout_revision: u64,
}

impl RefreshSnapshot {
    pub(crate) fn logout_since(&self, previous: &Self) -> bool {
        self.logout_revision != previous.logout_revision
    }
}

pub(crate) enum RefreshPublication {
    Published,
    Changed(Option<Box<Credentials>>),
}

/// The credentials stored at one moment, answering queries without touching
/// the store again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CredentialSnapshot {
    entries: Vec<StoredCredential>,
}

impl CredentialSnapshot {
    /// The stored credential answering a query, or nothing at all.
    ///
    /// Two entries answering the same query is nothing rather than one of
    /// them, as for [`CredentialStore::load`].
    ///
    /// # Errors
    ///
    /// [`EndpointError`] when the query names an endpoint or resource no
    /// credential can be filed under.
    pub fn find(&self, wanted: CredentialQuery<'_>) -> Result<Option<Credentials>, EndpointError> {
        Ok(self.find_canonical(&CanonicalQuery::new(wanted)?))
    }

    fn find_canonical(&self, wanted: &CanonicalQuery<'_>) -> Option<Credentials> {
        let mut matched = None;
        for entry in &self.entries {
            if entry.server_identity != wanted.server_identity || entry.credentials.endpoint != wanted.endpoint {
                continue;
            }
            if wanted
                .resource
                .as_deref()
                .is_some_and(|resource| entry.credentials.resource != resource)
            {
                continue;
            }
            if wanted.issuer.is_some_and(|issuer| entry.credentials.issuer != issuer) {
                continue;
            }
            if matched.is_some() {
                return None;
            }
            matched = Some(entry);
        }
        matched.map(|entry| entry.credentials.clone())
    }
}

/// Why the stored credentials could not be read or changed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// The credentials directory is not one credentials can be kept in.
    #[error("the credentials directory cannot hold credentials: {0}")]
    Directory(DurableError),
    /// The stored credentials are there and could not be read.
    #[error("the stored credentials could not be read: {0}")]
    Unreadable(HostFailureError),
    /// What is stored is not a credential store this runtime can read.
    #[error("the stored credentials are not a credential store")]
    Malformed,
    /// The store is larger than one may be.
    #[error("the credential store is larger than a credential store may be")]
    TooLarge,
    /// Somebody else is changing the store.
    #[error("another trogonai is changing the stored credentials: {0}")]
    Locked(LockError),
    /// The store was not replaced, so the old credentials are still stored.
    #[error("the credentials were not saved: {0}")]
    NotSaved(DurableError),
    /// The stored credentials are there and stay there.
    #[error("the stored credentials were not removed: {0}")]
    NotRemoved(HostFailureError),
    /// The host's credential store did not keep what it was given.
    #[error("the credential store did not keep what it was given")]
    WriteMismatch,
    /// The host's credential store refused.
    #[error("the host credential store refused: {0}")]
    Host(SecretError),
    /// The endpoint is not one a credential can be filed under.
    #[error("the endpoint is not one credentials can be filed under: {0}")]
    Endpoint(#[from] EndpointError),
    /// The caller stopped asking.
    #[error("the operation was cancelled")]
    Cancelled,
}

/// A locked credentials directory, unlocked when this is dropped.
struct LockedDirectory {
    directory: PrivateStore,
    _lock: PrivateFileLock,
}

/// The MCP credential store, under the profile directory of one person's home.
///
/// Resolving `HOME` and opening it are not steps of a load here, because the
/// store cannot be built without the open directory. Whoever assembles the host
/// does that once, rather than every read answering for it again.
#[derive(Clone)]
pub struct CredentialStore {
    home: PrivateStore,
    profile: LeafName,
    directory: LeafName,
    file: LeafName,
    lock_file: LeafName,
    publication: Option<CredentialPublication>,
    secrets: Arc<dyn SecretStore>,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
}

impl std::fmt::Debug for CredentialStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialStore")
            .field("directory", &self.directory)
            .field("file", &self.file)
            .field("backend", &self.backend())
            .finish_non_exhaustive()
    }
}

impl CredentialStore {
    /// The store under an already-open home directory.
    #[must_use]
    pub fn new(
        home: PrivateStore,
        secrets: Arc<dyn SecretStore>,
        clock: Arc<dyn Clock>,
        timer: Arc<dyn Timer>,
    ) -> Self {
        Self {
            profile: home.profile_directory(),
            home,
            directory: const { LeafName::from_static(Profile::MCP_CREDENTIALS_DIR) },
            file: const { LeafName::from_static(Profile::MCP_CREDENTIALS_FILE) },
            lock_file: const { LeafName::from_static(LOCK_FILE_NAME) },
            publication: None,
            secrets,
            clock,
            timer,
        }
    }

    /// Selects a profile beneath the already-open parent directory.
    #[must_use]
    pub fn with_profile_directory(mut self, profile: LeafName) -> Self {
        self.profile = profile;
        self
    }

    /// Where this store keeps its credentials.
    #[must_use]
    pub fn backend(&self) -> StorageBackend {
        StorageBackend::of(self.secrets.as_ref())
    }

    /// The stored credential answering a query, or nothing at all.
    ///
    /// Two stored entries answering the same query is nothing rather than one of
    /// them: the caller asked which credential to send, and picking either would
    /// be picking at random.
    ///
    /// # Errors
    ///
    /// [`StoreError::Malformed`] for stored bytes that are not a store,
    /// [`StoreError::Locked`] when another runtime holds the lock, and the rest as
    /// the store cannot be reached.
    pub async fn load(
        &self,
        wanted: CredentialQuery<'_>,
        cancel: &CancelToken,
    ) -> Result<Option<Credentials>, StoreError> {
        let query = CanonicalQuery::new(wanted)?;
        let snapshot = self.snapshot(cancel).await?;
        Ok(snapshot.find_canonical(&query))
    }

    /// Everything stored, read once.
    ///
    /// Answering many queries from one snapshot costs one read of the store
    /// instead of one per query, which matters when a read reaches into the
    /// host's credential store.
    ///
    /// # Errors
    ///
    /// As [`Self::load`].
    pub async fn snapshot(&self, cancel: &CancelToken) -> Result<CredentialSnapshot, StoreError> {
        let backend = self.backend();
        let Some(open) = self.open_for_read(backend, cancel).await? else {
            return Ok(CredentialSnapshot::default());
        };
        let parsed = self.read_store(&open.directory, backend, cancel).await?;
        Ok(CredentialSnapshot {
            entries: parsed.entries,
        })
    }

    /// Whether a credential answering a query is stored.
    ///
    /// # Errors
    ///
    /// As [`Self::load`].
    pub async fn status(&self, wanted: CredentialQuery<'_>, cancel: &CancelToken) -> Result<Status, StoreError> {
        Ok(if self.load(wanted, cancel).await?.is_some() {
            Status::Authenticated
        } else {
            Status::Missing
        })
    }

    /// Restricts saves to the lifetime of the runtime that authorized them.
    #[must_use]
    pub fn with_publication(mut self, publication: CredentialPublication) -> Self {
        self.publication = Some(publication);
        self
    }

    /// Stores a credential, replacing the one already there for that identity.
    ///
    /// Unreadable entries already in the store are dropped on the way out, and
    /// their count is reported as [`SaveResult::repaired_entries`].
    ///
    /// # Errors
    ///
    /// [`StoreError::NotSaved`] when the store could not be replaced,
    /// [`StoreError::WriteMismatch`] when the host's credential store did not
    /// keep what it was handed, and the rest as [`Self::load`].
    pub async fn save(
        &self,
        server_identity: &str,
        credentials: &Credentials,
        cancel: &CancelToken,
    ) -> Result<SaveResult, StoreError> {
        let backend = self.backend();
        let open = self.open_for_write(cancel).await?;
        let _publication = self
            .publication
            .as_ref()
            .map(CredentialPublication::acquire)
            .transpose()?;
        let parsed = self.read_store(&open.directory, backend, cancel).await?;
        let mut entries = parsed.entries;
        let replacement = StoredCredential {
            server_identity: server_identity.to_owned(),
            credentials: credentials.clone(),
        };
        match entries
            .iter_mut()
            .find(|entry| entry.is_same_as(server_identity, credentials))
        {
            Some(entry) => *entry = replacement,
            None => entries.push(replacement),
        }
        self.write_entries(&open.directory, &entries, backend, cancel).await?;
        Ok(SaveResult {
            repaired_entries: parsed.rejected_entries,
        })
    }

    pub(crate) fn elapsed(&self) -> Duration {
        self.clock.elapsed()
    }

    pub(crate) async fn coordinate_refresh(
        &self,
        server: &str,
        credentials: &Credentials,
        within: Duration,
        cancel: &CancelToken,
    ) -> Result<PrivateFileLock, StoreError> {
        let identity = LoginIdentity::new(server, credentials)?;
        let profile = self.home.child(&self.profile).await.map_err(StoreError::Directory)?;
        let directory = profile.child(&self.directory).await.map_err(StoreError::Directory)?;
        directory
            .lock(
                &identity.lock_name(),
                within,
                self.clock.as_ref(),
                self.timer.as_ref(),
                cancel,
            )
            .await
            .map_err(StoreError::Locked)
    }

    pub(crate) async fn refresh_snapshot(
        &self,
        query: CredentialQuery<'_>,
        cancel: &CancelToken,
    ) -> Result<RefreshSnapshot, StoreError> {
        let open = self.open_for_write(cancel).await?;
        let parsed = self.read_store(&open.directory, self.backend(), cancel).await?;
        let credentials = CredentialSnapshot {
            entries: parsed.entries,
        }
        .find(query)?;
        let logout_revision = Self::logout_revision(&open.directory, query.server_identity, query.endpoint).await?;
        Ok(RefreshSnapshot {
            credentials,
            logout_revision,
        })
    }

    async fn logout_revision(directory: &PrivateStore, server: &str, endpoint: &str) -> Result<u64, StoreError> {
        let name = identity_file("logout", &[server, &canonical_resource(endpoint)?]);
        let Some(file) = directory
            .handle()
            .open_child_file(&name)
            .await
            .map_err(StoreError::Unreadable)?
        else {
            return Ok(0);
        };
        let stat = file.stat().await.map_err(StoreError::Unreadable)?;
        if !stat.is_lone_file() || !stat.is_private_file() {
            return Err(StoreError::Directory(DurableError::PathUnsafe));
        }
        let bytes = file.read_all(8).await.map_err(StoreError::Unreadable)?;
        let bytes: [u8; 8] = bytes.try_into().map_err(|_| StoreError::Malformed)?;
        Ok(u64::from_be_bytes(bytes))
    }

    pub(crate) async fn publish_refresh(
        &self,
        query: CredentialQuery<'_>,
        expected: &RefreshSnapshot,
        refreshed: &Credentials,
        cancel: &CancelToken,
    ) -> Result<RefreshPublication, StoreError> {
        let backend = self.backend();
        let open = self.open_for_write(cancel).await?;
        let parsed = self.read_store(&open.directory, backend, cancel).await?;
        let mut snapshot = CredentialSnapshot {
            entries: parsed.entries,
        };
        let current = snapshot.find(query)?;
        let logout_revision = Self::logout_revision(&open.directory, query.server_identity, query.endpoint).await?;
        if current != expected.credentials || logout_revision != expected.logout_revision {
            return Ok(RefreshPublication::Changed(current.map(Box::new)));
        }
        let replacement = StoredCredential {
            server_identity: query.server_identity.to_owned(),
            credentials: refreshed.clone(),
        };
        match snapshot
            .entries
            .iter_mut()
            .find(|entry| entry.is_same_as(query.server_identity, refreshed))
        {
            Some(entry) => *entry = replacement,
            None => snapshot.entries.push(replacement),
        }
        let _publication = self
            .publication
            .as_ref()
            .map(CredentialPublication::acquire)
            .transpose()?;
        self.write_entries(&open.directory, &snapshot.entries, backend, cancel)
            .await?;
        Ok(RefreshPublication::Published)
    }

    /// Removes every credential a server holds for an endpoint.
    ///
    /// # Errors
    ///
    /// As [`Self::save`], plus [`StoreError::NotRemoved`] when the store file is
    /// there and stays there.
    pub async fn delete(
        &self,
        server_identity: &str,
        endpoint: &str,
        cancel: &CancelToken,
    ) -> Result<Removal, StoreError> {
        let backend = self.backend();
        let endpoint = canonical_resource(endpoint)?;
        let Some(open) = self.open_for_read(backend, cancel).await? else {
            return Ok(Removal::NOTHING);
        };
        let parsed = self.read_store(&open.directory, backend, cancel).await?;
        let (gone, kept): (Vec<_>, Vec<_>) = parsed
            .entries
            .into_iter()
            .partition(|entry| entry.server_identity == server_identity && entry.credentials.endpoint == endpoint);
        let entries = kept;
        let removed = gone.len();
        let revision = Self::logout_revision(&open.directory, server_identity, &endpoint)
            .await?
            .checked_add(1)
            .ok_or(StoreError::Malformed)?;
        let _publication = self
            .publication
            .as_ref()
            .map(CredentialPublication::acquire)
            .transpose()?;
        Self::still_wanted(cancel)?;
        // Keep logout history after the last grant disappears, so an absent
        // pre-refresh snapshot cannot mistake a completed logout for no login.
        open.directory
            .replace(
                &identity_file("logout", &[server_identity, &endpoint]),
                &revision.to_be_bytes(),
            )
            .await
            .map_err(StoreError::NotSaved)?;
        if removed == 0 && parsed.rejected_entries == 0 {
            return Ok(Removal::NOTHING);
        }

        let durable = if entries.is_empty() {
            self.clear(&open.directory, backend, cancel).await?
        } else {
            self.write_entries(&open.directory, &entries, backend, cancel).await?;
            true
        };
        Ok(Removal {
            removed,
            credentials: gone.into_iter().map(|entry| entry.credentials).collect(),
            repaired_entries: parsed.rejected_entries,
            durable,
        })
    }

    /// Takes the lock, creating the credentials directory if it is new.
    async fn open_for_write(&self, cancel: &CancelToken) -> Result<LockedDirectory, StoreError> {
        let profile = self.home.child(&self.profile).await.map_err(StoreError::Directory)?;
        let directory = profile.child(&self.directory).await.map_err(StoreError::Directory)?;
        self.lock(directory, cancel).await
    }

    /// Takes the lock for a read, creating what the backend needs and no more.
    ///
    /// A host keeping the store in its own credential store still locks the
    /// directory, because the lock is what keeps two runtime processes from each
    /// writing half a store, and that is true wherever the bytes end up.
    async fn open_for_read(
        &self,
        backend: StorageBackend,
        cancel: &CancelToken,
    ) -> Result<Option<LockedDirectory>, StoreError> {
        match backend {
            StorageBackend::ProfileFile => self.open_existing(cancel).await,
            StorageBackend::Keychain => self.open_for_write(cancel).await.map(Some),
        }
    }

    /// Takes the lock, creating nothing.
    ///
    /// `None` means there is no credentials directory, so there is nothing
    /// stored and making one to discover that would write on a read.
    async fn open_existing(&self, cancel: &CancelToken) -> Result<Option<LockedDirectory>, StoreError> {
        let Some(profile) = self
            .home
            .existing_child(&self.profile)
            .await
            .map_err(StoreError::Directory)?
        else {
            return Ok(None);
        };
        let Some(directory) = profile
            .existing_child(&self.directory)
            .await
            .map_err(StoreError::Directory)?
        else {
            return Ok(None);
        };
        self.lock(directory, cancel).await.map(Some)
    }

    async fn lock(&self, directory: PrivateStore, cancel: &CancelToken) -> Result<LockedDirectory, StoreError> {
        let lock = directory
            .lock(
                &self.lock_file,
                MUTATION_LOCK_WAIT,
                self.clock.as_ref(),
                self.timer.as_ref(),
                cancel,
            )
            .await
            .map_err(StoreError::Locked)?;
        Ok(LockedDirectory { directory, _lock: lock })
    }

    /// Everything stored, from wherever this host keeps it.
    ///
    /// A profile file found on a host that keeps the store in its credential
    /// store is an older runtime's, and is moved before it is answered with. The move
    /// writes the credential store first and removes the file second, so a crash
    /// between them leaves the file to be migrated again rather than losing it.
    async fn read_store(
        &self,
        directory: &PrivateStore,
        backend: StorageBackend,
        cancel: &CancelToken,
    ) -> Result<ParsedStore, StoreError> {
        Self::still_wanted(cancel)?;
        let from_file = self.read_file(directory).await?;
        match (read_decision(backend, from_file.is_some()), from_file) {
            (ReadDecision::UseProfileFile, from_file) => {
                return Ok(from_file.unwrap_or_default());
            }
            (ReadDecision::MigrateProfileFile, Some(parsed)) => {
                self.write_keychain(&parsed.entries, cancel).await?;
                Self::still_wanted(cancel)?;
                self.remove_file(directory).await?;
                return Ok(parsed);
            }
            (ReadDecision::MigrateProfileFile | ReadDecision::ReadKeychain, _) => {}
        }

        Self::still_wanted(cancel)?;
        let Some(stored) = self
            .secrets
            .load(Profile::MCP_CREDENTIALS_FILE)
            .await
            .map_err(StoreError::Host)?
        else {
            return Ok(ParsedStore::default());
        };
        if stored.len() > MAX_STORE_BYTES {
            return Err(StoreError::TooLarge);
        }
        parse_store(stored.as_bytes())
    }

    /// The store as the profile file holds it, or nothing when there is no file.
    async fn read_file(&self, directory: &PrivateStore) -> Result<Option<ParsedStore>, StoreError> {
        let Some(file) = directory
            .handle()
            .open_child_file(&self.file)
            .await
            .map_err(StoreError::Unreadable)?
        else {
            return Ok(None);
        };
        let stat = file.stat().await.map_err(StoreError::Unreadable)?;
        if !stat.is_lone_file() {
            return Err(StoreError::Directory(DurableError::PathUnsafe));
        }
        if !stat.is_private_file() {
            return Err(StoreError::Directory(DurableError::PermissionsUnsupported));
        }
        let bytes = file.read_all(MAX_STORE_BYTES).await.map_err(StoreError::Unreadable)?;
        parse_store(&bytes).map(Some)
    }

    /// Puts the store where this host keeps it.
    async fn write_entries(
        &self,
        directory: &PrivateStore,
        entries: &[StoredCredential],
        backend: StorageBackend,
        cancel: &CancelToken,
    ) -> Result<(), StoreError> {
        match backend {
            StorageBackend::ProfileFile => {
                let bytes = serialize_store(entries)?;
                directory
                    .replace(&self.file, bytes.as_bytes())
                    .await
                    .map_err(StoreError::NotSaved)
            }
            StorageBackend::Keychain => self.write_keychain(entries, cancel).await,
        }
    }

    /// Writes the store to the host's credential store, and reads it back.
    ///
    /// A credential store that quietly kept something other than what it was
    /// handed would leave the runtime believing a person is signed in when they are not,
    /// so the write is only a write once it reads back as itself.
    async fn write_keychain(&self, entries: &[StoredCredential], cancel: &CancelToken) -> Result<(), StoreError> {
        let bytes = serialize_store(entries)?;
        Self::still_wanted(cancel)?;
        self.secrets
            .store(Profile::MCP_CREDENTIALS_FILE, &bytes)
            .await
            .map_err(StoreError::Host)?;
        Self::still_wanted(cancel)?;
        let persisted = self
            .secrets
            .load(Profile::MCP_CREDENTIALS_FILE)
            .await
            .map_err(StoreError::Host)?
            .ok_or(StoreError::WriteMismatch)?;
        if persisted == bytes {
            Ok(())
        } else {
            Err(StoreError::WriteMismatch)
        }
    }

    /// Removes the store entirely, reporting whether the removal is durable.
    async fn clear(
        &self,
        directory: &PrivateStore,
        backend: StorageBackend,
        cancel: &CancelToken,
    ) -> Result<bool, StoreError> {
        if matches!(backend, StorageBackend::Keychain) {
            Self::still_wanted(cancel)?;
            self.secrets
                .delete(Profile::MCP_CREDENTIALS_FILE)
                .await
                .map_err(StoreError::Host)?;
        }
        self.remove_file(directory).await
    }

    /// Removes the profile file, reporting whether the removal is durable.
    async fn remove_file(&self, directory: &PrivateStore) -> Result<bool, StoreError> {
        match directory.handle().remove_child(&self.file).await {
            Ok(()) => {}
            Err(HostFailureError::NotFound) => return Ok(true),
            Err(failure) => return Err(StoreError::NotRemoved(failure)),
        }
        Ok(directory.sync().await.is_ok())
    }

    /// Refuses to carry on with an operation the caller stopped asking for.
    fn still_wanted(cancel: &CancelToken) -> Result<(), StoreError> {
        if cancel.is_cancelled() {
            return Err(StoreError::Cancelled);
        }
        Ok(())
    }
}

/// A credential store as it was read, with unreadable entries counted aside.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ParsedStore {
    entries: Vec<StoredCredential>,
    rejected_entries: usize,
}

/// Reads a credential store.
///
/// Unreadable credential objects are skipped and counted rather than refusing
/// the whole document: a single corrupt entry must not strand every other
/// credential in the file. The document envelope itself (version, credentials
/// array) still has to be well-formed.
fn parse_store(bytes: &[u8]) -> Result<ParsedStore, StoreError> {
    let document: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| StoreError::Malformed)?;
    let object = document.as_object().ok_or(StoreError::Malformed)?;
    if object.get("version").and_then(serde_json::Value::as_i64) != Some(SCHEMA_VERSION) {
        return Err(StoreError::Malformed);
    }
    let values = object
        .get("credentials")
        .and_then(serde_json::Value::as_array)
        .ok_or(StoreError::Malformed)?;

    let mut entries = Vec::with_capacity(values.len());
    let mut rejected_entries = 0;
    for value in values {
        let Some(entry) = value.as_object() else {
            rejected_entries += 1;
            continue;
        };
        let server_identity = match required_string(entry, "server_identity") {
            Ok(identity) => identity,
            Err(StoreError::Malformed) => {
                rejected_entries += 1;
                continue;
            }
            Err(other) => return Err(other),
        };
        let credentials = match parse_credentials(entry) {
            Ok(credentials) => credentials,
            Err(StoreError::Malformed) => {
                rejected_entries += 1;
                continue;
            }
            Err(other) => return Err(other),
        };
        entries.push(StoredCredential {
            server_identity,
            credentials,
        });
    }
    Ok(ParsedStore {
        entries,
        rejected_entries,
    })
}

/// Reads one stored credential.
fn parse_credentials(entry: &serde_json::Map<String, serde_json::Value>) -> Result<Credentials, StoreError> {
    Ok(Credentials {
        endpoint: required_string(entry, "endpoint")?,
        resource: required_string(entry, "resource")?,
        issuer: required_string(entry, "issuer")?,
        client_id: optional_string(entry, "client_id")?,
        client_secret: optional_secret(entry, "client_secret")?,
        access_token: required_secret(entry, "access_token")?,
        refresh_token: optional_secret(entry, "refresh_token")?,
        scope: string_allow_empty(entry, "scope")?,
        token_type: required_string(entry, "token_type")?,
        token_endpoint_auth_method: required_string(entry, "token_endpoint_auth_method")?,
        expires_at_ms: match entry.get("expires_at_ms") {
            Some(serde_json::Value::Null) => i64::MAX,
            Some(value) => value.as_i64().ok_or(StoreError::Malformed)?,
            None => return Err(StoreError::Malformed),
        },
        authorization_endpoint: optional_string(entry, "authorization_endpoint")?,
        token_endpoint: required_string(entry, "token_endpoint")?,
        revocation_endpoint: optional_string(entry, "revocation_endpoint")?,
    })
}

/// A field that has to be there and has to say something.
fn required_string(entry: &serde_json::Map<String, serde_json::Value>, key: &str) -> Result<String, StoreError> {
    let text = entry
        .get(key)
        .and_then(serde_json::Value::as_str)
        .ok_or(StoreError::Malformed)?;
    if text.is_empty() {
        return Err(StoreError::Malformed);
    }
    Ok(text.to_owned())
}

fn string_allow_empty(entry: &serde_json::Map<String, serde_json::Value>, key: &str) -> Result<String, StoreError> {
    entry
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or(StoreError::Malformed)
}

/// A field that may be absent or null, and otherwise has to say something.
fn optional_string(
    entry: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<Option<String>, StoreError> {
    match entry.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(_) => required_string(entry, key).map(Some),
    }
}

/// The same as [`required_string`], for a field nobody else may read.
fn required_secret(entry: &serde_json::Map<String, serde_json::Value>, key: &str) -> Result<Credential, StoreError> {
    Credential::new(&required_string(entry, key)?).map_err(|_| StoreError::Malformed)
}

/// The same as [`optional_string`], for a field nobody else may read.
fn optional_secret(
    entry: &serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Result<Option<Credential>, StoreError> {
    match optional_string(entry, key)? {
        None => Ok(None),
        Some(text) => Credential::new(&text).map(Some).map_err(|_| StoreError::Malformed),
    }
}

/// The credential store as it is written, with its keys in the order they are kept.
#[derive(Serialize)]
struct StoreDocument<'a> {
    version: i64,
    credentials: Vec<CredentialDocument<'a>>,
}

/// One credential as it is written.
#[derive(Serialize)]
struct CredentialDocument<'a> {
    server_identity: &'a str,
    endpoint: &'a str,
    resource: &'a str,
    issuer: &'a str,
    client_id: Option<&'a str>,
    client_secret: Option<&'a str>,
    access_token: &'a str,
    refresh_token: Option<&'a str>,
    scope: &'a str,
    token_type: &'a str,
    token_endpoint_auth_method: &'a str,
    expires_at_ms: i64,
    authorization_endpoint: Option<&'a str>,
    token_endpoint: &'a str,
    revocation_endpoint: Option<&'a str>,
}

/// Writes a credential store.
fn serialize_store(entries: &[StoredCredential]) -> Result<String, StoreError> {
    let credentials = entries
        .iter()
        .map(|entry| CredentialDocument {
            server_identity: &entry.server_identity,
            endpoint: &entry.credentials.endpoint,
            resource: &entry.credentials.resource,
            issuer: &entry.credentials.issuer,
            client_id: entry.credentials.client_id.as_deref(),
            client_secret: entry.credentials.client_secret.as_ref().map(Credential::expose),
            access_token: entry.credentials.access_token.expose(),
            refresh_token: entry.credentials.refresh_token.as_ref().map(Credential::expose),
            scope: &entry.credentials.scope,
            token_type: &entry.credentials.token_type,
            token_endpoint_auth_method: &entry.credentials.token_endpoint_auth_method,
            expires_at_ms: entry.credentials.expires_at_ms,
            authorization_endpoint: entry.credentials.authorization_endpoint.as_deref(),
            token_endpoint: &entry.credentials.token_endpoint,
            revocation_endpoint: entry.credentials.revocation_endpoint.as_deref(),
        })
        .collect();
    let document = StoreDocument {
        version: SCHEMA_VERSION,
        credentials,
    };
    #[expect(
        clippy::expect_used,
        reason = "a document of strings, numbers and lists of them always serializes as JSON"
    )]
    let text = serde_json::to_string(&document).expect(SERIALIZE_CANNOT_FAIL);
    if text.len() > MAX_STORE_BYTES {
        return Err(StoreError::TooLarge);
    }
    Ok(text)
}

#[cfg(test)]
mod tests;
