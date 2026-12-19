//! What a fetched page leaves behind on disk, and the names it is allowed.
//!
//! So a handle is checked rather than trusted. It must start with `artifact-`,
//! hold nothing but letters, digits, `-` and `.`, contain no `..`, stay under
//! 160 bytes, and end in one of eight extensions the runtime knows how to write. Between
//! them those rules leave nothing that could escape the directory or land on a
//! name the store itself uses, and the check runs on the way in and on the way
//! out both, because the store is a directory other processes can also write to.
//!
//! A store also has a ceiling, in bytes and in files, and reserving against it
//! happens before the write rather than after: a fetch that would put the store
//! over is refused while refusing it is still free, and a write that then fails
//! gives the reservation back. A write dropped before it finished, or one whose
//! file may be in place without being confirmed, is settled by counting the
//! directory again before the next reservation.
//!
//! The directory itself is the private-state seam: names are resolved inside the
//! store's own open handle rather than by building a path, the store is created
//! `0700` and confirmed to still be `0700`, and a write lands as a whole file or
//! not at all.

use crate::constants::ALLOWED_EXTENSIONS;
pub use crate::constants::DEFAULT_MAX_BYTES;
pub use crate::constants::DEFAULT_MAX_FILES;
pub use crate::constants::RELATIVE_DIR;
use std::fmt;
use std::time::SystemTime;

use trogonai_harness_host::{Clock, DurableError, Entropy, FileKind, HostFailureError, LeafName, PrivateStore};

/// What a store is not allowed to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ArtifactError {
    /// The name is not one this store hands out.
    #[error("an artifact handle is not one")]
    InvalidHandle,
    /// The store already holds as many bytes as it may.
    #[error("an artifact store holds as many bytes as it may")]
    QuotaExceeded,
    /// The store already holds as many files as it may.
    #[error("an artifact store holds as many files as it may")]
    FileCapExceeded,
}

/// How much one store may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The most bytes it may hold.
    pub max_bytes: usize,
    /// The most files it may hold.
    pub max_files: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_BYTES,
            max_files: DEFAULT_MAX_FILES,
        }
    }
}

/// How long an artifact is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RetentionScope {
    /// As long as the session that fetched it.
    #[default]
    Session,
}

impl RetentionScope {
    /// The word the model and the tool output use for it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
        }
    }
}

/// The name of one artifact, already checked.
///
/// Checked on the way in rather than where it is used, so that a value of this type is one a
/// path may be built from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ArtifactHandle(String);

impl ArtifactHandle {
    const MAX_BYTES: usize = 160;
    const PREFIX: &'static str = "artifact-";

    /// Reads back a handle somebody else is holding.
    ///
    /// # Errors
    ///
    /// [`ArtifactError::InvalidHandle`] for a name that could name something
    /// other than one of this store's own files.
    pub fn parse(handle: &str) -> Result<Self, ArtifactError> {
        if handle.is_empty() || handle.len() > Self::MAX_BYTES {
            return Err(ArtifactError::InvalidHandle);
        }
        if !handle.starts_with(Self::PREFIX) || handle.contains("..") {
            return Err(ArtifactError::InvalidHandle);
        }
        if !handle
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.')
        {
            return Err(ArtifactError::InvalidHandle);
        }
        if !has_allowed_extension(handle) {
            return Err(ArtifactError::InvalidHandle);
        }
        Ok(Self(handle.to_owned()))
    }

    /// Makes up a fresh handle for something about to be written.
    ///
    /// The moment and the randomness are the caller's, because a handle has to
    /// be unique among concurrent writers and neither is available here.
    ///
    /// # Errors
    ///
    /// [`ArtifactError::InvalidHandle`] if what was composed would not be
    /// readable back, which is what an extension the runtime does not write would mean.
    pub fn compose(now_nanos: i128, randomness: [u8; 8], extension: &str) -> Result<Self, ArtifactError> {
        let mut handle = format!("{}{now_nanos}-", Self::PREFIX);
        handle.push_str(&trogonai_harness_types::hex::encode(&randomness));
        handle.push('.');
        handle.push_str(extension);
        Self::parse(&handle)
    }

    /// The handle as it travels through model output.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The handle as the host takes an entry name.
    #[expect(
        clippy::expect_used,
        reason = "parse admits only non-empty `artifact-` names of letters, digits, `-` and `.`, which are always leaf names"
    )]
    fn leaf(&self) -> LeafName {
        LeafName::new(self.0.as_str()).expect("an artifact handle is a leaf name")
    }
}

impl fmt::Display for ArtifactHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One thing a fetch left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artifact {
    /// What the model calls it.
    pub handle: ArtifactHandle,
    /// What it is, with the parameters stripped and the case flattened.
    pub mime_type: String,
    /// How large it is.
    pub byte_count: usize,
    /// How long it is kept.
    pub retention_scope: RetentionScope,
    /// Where a person would find it.
    pub display_path: String,
}

/// What one store has already spent of what it may hold.
///
/// Here they are behind `&mut self`, so whatever owns the store decides how it is shared and
/// the accounting itself stays pure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Quota {
    limits: Limits,
    used_bytes: usize,
    file_count: usize,
}

impl Quota {
    /// A store that holds nothing yet.
    #[must_use]
    pub const fn new(limits: Limits) -> Self {
        Self {
            limits,
            used_bytes: 0,
            file_count: 0,
        }
    }

    /// Claims room for a write that has not happened yet.
    ///
    /// # Errors
    ///
    /// [`ArtifactError::QuotaExceeded`] when the bytes would not fit, and
    /// [`ArtifactError::FileCapExceeded`] when the file would not.
    pub fn reserve(&mut self, byte_count: usize) -> Result<(), ArtifactError> {
        if byte_count > self.limits.max_bytes || self.used_bytes > self.limits.max_bytes - byte_count {
            return Err(ArtifactError::QuotaExceeded);
        }
        if self.file_count >= self.limits.max_files {
            return Err(ArtifactError::FileCapExceeded);
        }
        self.used_bytes += byte_count;
        self.file_count += 1;
        Ok(())
    }

    /// Gives back room claimed for a write that did not happen.
    pub fn rollback(&mut self, byte_count: usize) {
        self.used_bytes -= self.used_bytes.min(byte_count);
        self.file_count = self.file_count.saturating_sub(1);
    }

    /// How many bytes the store holds.
    #[must_use]
    pub const fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    /// How many files the store holds.
    #[must_use]
    pub const fn file_count(&self) -> usize {
        self.file_count
    }

    /// What this store may hold.
    #[must_use]
    pub const fn limits(&self) -> Limits {
        self.limits
    }

    /// Counts a file the store is already holding.
    ///
    /// Unlike [`Quota::reserve`], which is deciding whether one more write is
    /// allowed, this is adding up what is already on disk. A store that is
    /// over either ceiling is a store the runtime will not write to, so both report the
    /// same thing: it holds more than it may.
    ///
    /// # Errors
    ///
    /// [`ArtifactError::QuotaExceeded`] once either ceiling is passed.
    pub fn record(&mut self, size: u64) -> Result<(), ArtifactError> {
        let used = checked_add(self.used_bytes, size).ok_or(ArtifactError::QuotaExceeded)?;
        let count = self.file_count + 1;
        if used > self.limits.max_bytes || count > self.limits.max_files {
            return Err(ArtifactError::QuotaExceeded);
        }
        self.used_bytes = used;
        self.file_count = count;
        Ok(())
    }
}

/// Adds a file's size onto a running total, refusing a total that would not fit.
#[must_use]
pub fn checked_add(total: usize, size: u64) -> Option<usize> {
    total.checked_add(usize::try_from(size).ok()?)
}

/// What a `Content-Type` header means once its parameters and case are gone.
///
/// A header the runtime could make nothing of becomes `application/octet-stream`, which
/// is what the bytes are when nobody says otherwise.
#[must_use]
pub fn normalized_mime(mime_type: &str) -> String {
    let essential = essential_mime(mime_type);
    if essential.is_empty() {
        return "application/octet-stream".to_owned();
    }
    essential.to_ascii_lowercase()
}

/// What a file of this type is called on disk.
#[must_use]
pub fn extension_for_mime(mime_type: &str) -> &'static str {
    let essential = essential_mime(mime_type);
    for (candidate, extension) in [
        ("application/pdf", "pdf"),
        ("image/png", "png"),
        ("image/jpeg", "jpg"),
        ("image/gif", "gif"),
        ("image/webp", "webp"),
        ("image/svg+xml", "svg"),
        ("application/zip", "zip"),
    ] {
        if essential.eq_ignore_ascii_case(candidate) {
            return extension;
        }
    }
    "bin"
}

/// The type itself, without its parameters or the space around it.
fn essential_mime(mime_type: &str) -> &str {
    let essential = mime_type.split(';').next().unwrap_or(mime_type);
    essential.trim_matches([' ', '\t', '\r', '\n'])
}

/// Whether a name in the store is a write that was interrupted partway.
///
/// Those are the store's own leavings rather than artifacts, and reconciling
/// sweeps them.
#[must_use]
pub fn is_temp_name(name: &str) -> bool {
    name.starts_with(".artifact-") || name.contains(".tmp.")
}

/// Whether a name ends in something the store is willing to write.
#[must_use]
pub fn has_allowed_extension(handle: &str) -> bool {
    ALLOWED_EXTENSIONS.iter().any(|extension| handle.ends_with(extension))
}

/// What a store would not do, beyond what a handle or a ceiling refuses.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// The directory holds something the store did not put there.
    #[error("an artifact store holds something it did not write")]
    Corrupt,
    /// Nothing in the store goes by that name.
    #[error("an artifact store was asked for something it does not hold")]
    NotFound,
    /// The name or the ceiling refused the write.
    #[error(transparent)]
    Refused(#[from] ArtifactError),
    /// The directory would not take the new contents.
    #[error(transparent)]
    Durable(#[from] DurableError),
    /// The directory could not be asked.
    #[error(transparent)]
    Host(#[from] HostFailureError),
}

/// Where one session's fetched bytes live, and what it has spent of its ceiling.
///
/// The store is reconciled when it is opened rather than trusted: it is a
/// directory other processes can also write to, so what it holds is counted,
/// every name in it is checked to be one this store hands out, and the leavings
/// of writes that were interrupted are swept. A directory holding anything else
/// is [`StoreError::Corrupt`] rather than a directory the runtime writes more into.
///
/// Opening the store makes nothing: a session that never fetches anything has no
/// `artifacts/` directory. The first write makes whatever is missing and syncs each
/// directory into its parent before the file that depends on them is written.
pub struct Store {
    session_dir: PrivateStore,
    dir: Option<PrivateStore>,
    /// Whether this store has synced the directory names its writes depend on.
    names_durable: bool,
    display_dir: String,
    quota: Quota,
    /// Set from before a write's first await until its reservation is known to match the directory.
    recount_due: bool,
}

impl Store {
    /// Opens the store under a session, with the ceiling the runtime ships.
    ///
    /// `session_path` is only where a person would find the files; nothing is
    /// resolved through it. It is the caller's because the seam deals in open
    /// directories rather than in paths.
    ///
    /// # Errors
    ///
    /// See [`Store::open_with_limits`].
    pub async fn open(session_dir: &PrivateStore, session_path: &str) -> Result<Self, StoreError> {
        Self::open_with_limits(session_dir, session_path, Limits::default()).await
    }

    /// Opens the store under a session, with a ceiling of the caller's choosing.
    ///
    /// # Errors
    ///
    /// [`StoreError::Durable`] when the directory cannot be made private,
    /// [`StoreError::Corrupt`] when it holds something that is not an artifact,
    /// and [`StoreError::Refused`] when what it already holds is over the
    /// ceiling.
    pub async fn open_with_limits(
        session_dir: &PrivateStore,
        session_path: &str,
        limits: Limits,
    ) -> Result<Self, StoreError> {
        let mut store = Self {
            session_dir: session_dir.clone(),
            dir: Self::existing_dir(session_dir).await?,
            names_durable: false,
            display_dir: format!("{}/{RELATIVE_DIR}", session_path.trim_end_matches('/')),
            quota: Quota::new(limits),
            recount_due: false,
        };
        store.reconcile().await?;
        Ok(store)
    }

    /// The directory fetched bytes go into, when an earlier fetch made it.
    async fn existing_dir(session_dir: &PrivateStore) -> Result<Option<PrivateStore>, StoreError> {
        let Some(artifacts) = session_dir
            .existing_child(&crate::own_names::fixed_leaf("artifacts"))
            .await?
        else {
            return Ok(None);
        };
        Ok(artifacts
            .existing_child(&crate::own_names::fixed_leaf("web-fetch"))
            .await?)
    }

    /// The directory a write is about to land in, made if missing and synced into its parents.
    ///
    /// Finding a directory there does not say its name reached storage: a creation that failed, or a
    /// process that died, between making it and syncing it leaves one that looks complete. So the
    /// first write through a store syncs both parents whatever it found. A directory opened with the
    /// store stays the one written into, since its contents are what the quota counted.
    async fn writable_dir(&mut self) -> Result<PrivateStore, StoreError> {
        if let Some(dir) = self.dir.as_ref().filter(|_| self.names_durable) {
            return Ok(dir.clone());
        }
        let artifacts = self
            .session_dir
            .child(&crate::own_names::fixed_leaf("artifacts"))
            .await?;
        let dir = match &self.dir {
            Some(counted) => counted.clone(),
            None => artifacts.child(&crate::own_names::fixed_leaf("web-fetch")).await?,
        };
        self.session_dir.sync().await?;
        artifacts.sync().await?;
        self.names_durable = true;
        Ok(self.dir.insert(dir).clone())
    }

    /// What this store is called where two stores have to be told apart.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.display_dir
    }

    /// What the store has spent of what it may hold.
    #[must_use]
    pub const fn quota(&self) -> Quota {
        self.quota
    }

    /// Writes fetched bytes under a fresh handle.
    ///
    /// The moment and the randomness come from the host rather than from here,
    /// because the handle has to be unique among everything else writing into
    /// the same directory.
    ///
    /// # Errors
    ///
    /// See [`Store::write_with_handle`].
    pub async fn write(
        &mut self,
        clock: &dyn Clock,
        entropy: &dyn Entropy,
        mime_type: &str,
        bytes: &[u8],
    ) -> Result<Artifact, StoreError> {
        let mut randomness = [0u8; 8];
        entropy.fill(&mut randomness);
        let handle = ArtifactHandle::compose(
            nanos_since_epoch(clock.now()),
            randomness,
            extension_for_mime(mime_type),
        )?;
        self.write_with_handle(handle, mime_type, bytes).await
    }

    /// Writes fetched bytes under a handle the caller already has.
    ///
    /// Room is claimed before the write and given back if it does not happen,
    /// so a fetch that would put the store over is refused while refusing it is
    /// still free. The bytes land as a whole file or not at all. A dropped
    /// future cannot say whether they did, so the next write counts the
    /// directory again before claiming room.
    ///
    /// # Errors
    ///
    /// [`StoreError::Refused`] when the store has no room left, and
    /// [`StoreError::Durable`] when the directory would not take the file.
    pub async fn write_with_handle(
        &mut self,
        handle: ArtifactHandle,
        mime_type: &str,
        bytes: &[u8],
    ) -> Result<Artifact, StoreError> {
        if self.recount_due {
            self.reconcile().await?;
            self.recount_due = false;
        }
        self.quota.reserve(bytes.len())?;
        self.recount_due = true;
        let (written, settled) = match self.writable_dir().await {
            Ok(dir) => {
                let written = dir.replace(&handle.leaf(), bytes).await;
                // An unconfirmed rename can leave the file in place, so its room stays claimed.
                let settled = !matches!(written, Err(DurableError::Indeterminate(_)));
                (written.map_err(StoreError::Durable), settled)
            }
            Err(error) => (Err(error), true),
        };
        if settled {
            self.recount_due = false;
            if written.is_err() {
                self.quota.rollback(bytes.len());
            }
        }
        written?;
        Ok(Artifact {
            display_path: self.path_for(&handle),
            mime_type: normalized_mime(mime_type),
            byte_count: bytes.len(),
            retention_scope: RetentionScope::Session,
            handle,
        })
    }

    /// Reads back what a fetch left behind, up to `max_bytes` of it.
    ///
    /// # Errors
    ///
    /// [`StoreError::NotFound`] when nothing goes by that name,
    /// [`StoreError::Corrupt`] when something that is not a file does, and
    /// [`StoreError::Host`] when the file is larger than `max_bytes` or cannot
    /// be read.
    pub async fn read(&self, handle: &ArtifactHandle, max_bytes: usize) -> Result<Vec<u8>, StoreError> {
        if !self.contains(handle).await? {
            return Err(StoreError::NotFound);
        }
        let Some(file) = self.dir.as_ref().map(PrivateStore::handle) else {
            return Err(StoreError::NotFound);
        };
        let Some(file) = file.open_child_file(&handle.leaf()).await? else {
            return Err(StoreError::NotFound);
        };
        Ok(file.read_all(max_bytes).await?)
    }

    /// Whether the store still holds what this handle names.
    ///
    /// # Errors
    ///
    /// [`StoreError::Corrupt`] when the name is taken by something other than a
    /// regular file, which is somebody else's doing rather than the store's.
    pub async fn contains(&self, handle: &ArtifactHandle) -> Result<bool, StoreError> {
        let Some(dir) = self.dir.as_ref() else {
            return Ok(false);
        };
        let Some(stat) = dir.handle().stat_child(&handle.leaf()).await? else {
            return Ok(false);
        };
        if !matches!(stat.kind, FileKind::File) {
            return Err(StoreError::Corrupt);
        }
        Ok(true)
    }

    /// Counts what the directory already holds, sweeping interrupted writes.
    async fn reconcile(&mut self) -> Result<(), StoreError> {
        let Some(dir) = self.dir.as_ref().map(PrivateStore::handle) else {
            return Ok(());
        };
        let mut counted = Quota::new(self.quota.limits());

        for name in dir.children().await? {
            if is_temp_name(name.as_str()) {
                dir.remove_child(&name).await?;
                continue;
            }
            let stat = dir.stat_child(&name).await?.ok_or(StoreError::Corrupt)?;
            if !matches!(stat.kind, FileKind::File) {
                return Err(StoreError::Corrupt);
            }
            ArtifactHandle::parse(name.as_str())?;
            counted.record(stat.size)?;
        }

        self.quota = counted;
        Ok(())
    }

    /// Where a person would find what this handle names.
    fn path_for(&self, handle: &ArtifactHandle) -> String {
        format!("{}/{handle}", self.display_dir)
    }
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("dir", &self.display_dir)
            .field("quota", &self.quota)
            .finish_non_exhaustive()
    }
}

/// A moment as nanoseconds either side of the epoch.
///
/// A reading before 1970 means the machine's own clock is wrong, and a handle
/// minted from it is still unique, which is the property a handle needs.
fn nanos_since_epoch(now: SystemTime) -> i128 {
    match now.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => i128::try_from(after.as_nanos()).unwrap_or(i128::MAX),
        Err(before) => -i128::try_from(before.duration().as_nanos()).unwrap_or(i128::MAX),
    }
}

#[cfg(test)]
#[path = "web_fetch_artifacts_tests.rs"]
mod tests;
