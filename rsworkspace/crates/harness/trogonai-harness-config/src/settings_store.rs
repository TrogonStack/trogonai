//! The settings file itself: what is on disk, and whether the runtime may believe it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use trogonai_harness_host::private_state::{
    DurableError, FileKind, HostFailureError, LeafName, LockError, Mode, PrivateDirHandle, PrivateStore,
};
use trogonai_harness_host::{CancelToken, Clock, Entropy, Timer, Tracer, trace_log};
use trogonai_harness_types::Profile;

use crate::settings_backups::{CopyKind, fingerprint, save_copy, saved_order, taken_at};
use crate::settings_document::{
    DocumentError, MigrationFields, PatchApplication, UserPreferenceField, apply_permission_mutation,
    apply_project_mcp_mutation, apply_user_patch, apply_workspace_directory_mutation,
    remove_retired_presentation_settings, render_document,
};
use crate::settings_patch::{
    Availability, OpenMode, PermissionMutation, ProjectMcpMutation, SettingsMutation, SettingsScope, UserSettingsPatch,
    WorkspaceDirectoryMutation,
};
use crate::settings_validation::{CandidateError, MAX_SETTINGS_BYTES, validate_candidate};

mod constants;
use constants::{COMMIT_ATTEMPTS, LOCK_DEADLINE, LOCK_NAME, PRIMARY_NAME, TRACE_SCOPE};

/// What the settings file held, as far as reading it can tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrimaryLoad {
    /// Nothing is there.
    Absent,
    /// A JSON object, exactly as it is written on disk.
    Valid(Vec<u8>),
    /// Something is there that is not a JSON object.
    Invalid,
    /// Something is there that is larger than a settings file may be.
    Oversized,
}

/// What the settings file held, before anyone asked whether it parses.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RawPrimary {
    /// Nothing is there.
    Absent,
    /// These bytes are there.
    Bytes(Vec<u8>),
    /// Something is there that is larger than a settings file may be.
    Oversized,
}

/// How the settings file was reached, which decides how it is written back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reached {
    /// The name in the profile directory is the file itself, so a change is
    /// published by renaming a new file over that name.
    Directly,
    /// The name is a link somebody put there, so a change is written into
    /// whatever it points at and the link is left standing.
    ThroughLink,
}

/// Why the store could not answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreError {
    /// A symlink, a directory or a second link holds a name private state needs.
    #[error("the profile's durable state is not somewhere trogonai can safely use")]
    PathUnsafe,
    /// The host cannot hold private state to its owner.
    #[error("this host cannot restrict the profile's durable state to its owner")]
    PermissionsUnsupported,
    /// There is no durable home to change, or this store was not opened to write.
    #[error("this profile has no settings file trogonai may write")]
    Unavailable,
    /// Somebody else is changing the same file and did not finish in time.
    #[error("another trogonai is changing these settings")]
    LockBusy,
    /// This host has no advisory locks, so nobody can be alone with the file.
    #[error("this host cannot lock the settings file")]
    LockUnsupported,
    /// What is on disk is larger than a settings file may be.
    #[error("the settings file is larger than trogonai writes")]
    PrimaryTooLarge,
    /// What is on disk is not a settings document.
    #[error("the settings file does not hold settings")]
    InvalidFormat,
    /// The change would make the file larger than the runtime writes.
    #[error("this change would make the settings file larger than trogonai writes")]
    TooLarge,
    /// The changed document would not have loaded.
    #[error(transparent)]
    Invalid(CandidateError),
    /// The document on disk cannot hold the change.
    #[error(transparent)]
    Document(#[from] DocumentError),
    /// A preference being moved could not be copied aside first.
    #[error("trogonai-agent could not save what it was about to move")]
    MigrationSnapshotFailed,
    /// The change did not go through, and the old contents are still there.
    #[error("the settings file was not changed")]
    CommitFailed,
    /// The change may or may not have gone through.
    ///
    /// The new contents are in place but nothing has confirmed they reached
    /// storage, so a caller has to tell the person what the runtime does not know rather
    /// than report either outcome.
    #[error("trogonai-agent cannot tell whether the settings file was changed")]
    CommitIndeterminate,
    /// Somebody else committed first, every time.
    #[error("these settings kept changing underneath this change")]
    ConcurrentModification,
    /// The host failed in a way that says nothing about the path.
    #[error("{0}")]
    Host(#[from] HostFailureError),
}

impl StoreError {
    /// Kept because the trace lines a person reads name the error, and because
    /// the sentence shown for a failed settings change is chosen by this name.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::PathUnsafe => "PrivateStatePathUnsafe",
            Self::PermissionsUnsupported => "PrivateStatePermissionsUnsupported",
            Self::Unavailable => "SettingsStoreUnavailable",
            Self::LockBusy => "SettingsLockBusy",
            Self::LockUnsupported => "SettingsLockUnsupported",
            Self::PrimaryTooLarge => "SettingsPrimaryTooLarge",
            Self::InvalidFormat | Self::Invalid(_) | Self::Document(_) => "InvalidSettingsFormat",
            Self::TooLarge => "SettingsTooLarge",
            Self::MigrationSnapshotFailed => "SettingsMigrationSnapshotFailed",
            Self::CommitFailed => "SettingsCommitFailed",
            Self::CommitIndeterminate => "SettingsCommitIndeterminate",
            Self::ConcurrentModification => "SettingsConcurrentModification",
            Self::Host(_) => "PrivateStateHostFailure",
        }
    }
}

impl From<DurableError> for StoreError {
    fn from(error: DurableError) -> Self {
        match error {
            DurableError::PathUnsafe => Self::PathUnsafe,
            DurableError::PermissionsUnsupported => Self::PermissionsUnsupported,
            DurableError::AccessDenied => Self::Host(HostFailureError::PermissionDenied),
            DurableError::NotWritten(failure) | DurableError::Indeterminate(failure) | DurableError::Host(failure) => {
                Self::Host(failure)
            }
        }
    }
}

/// What a change the runtime made left behind of the settings it moved.
///
/// A settings file the runtime rewrites can be carrying keys from an older shape of it.
/// Those are moved rather than dropped, and what they held is copied aside
/// first, so this says how much moved and where the person can go read what it
/// used to say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LegacyCleanup {
    /// How many keys of the old shape were retired.
    pub fields_removed: usize,
    /// How many workspace sections retiring them touched.
    pub workspaces_changed: usize,
    /// Where the copies of what they held were written.
    pub recovery_paths: Vec<PathBuf>,
}

impl LegacyCleanup {
    /// Whether nothing of the old shape was touched.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fields_removed == 0 && self.workspaces_changed == 0 && self.recovery_paths.is_empty()
    }
}

/// A change that is on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedSettings {
    /// Which settings file it landed in.
    pub scope: SettingsScope,
    /// What it left behind of the settings it moved.
    pub cleanup: LegacyCleanup,
    /// How many stored permission rules it dropped.
    pub permission_rules_removed: usize,
    /// Whether a connected workspace server may no longer connect.
    pub authority_reduced: bool,
}

/// What asking for a change came to.
///
/// A change that asks for what the file already says is not a failure and is
/// not a write: the file is untouched and nothing was lost, which is a
/// different thing to report than either.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitOutcome {
    /// The file already said this.
    Unchanged,
    /// The file says it now.
    Committed(CommittedSettings),
}

/// A change that did not go through, with what it left behind on the way.
///
/// Here the failure carries them together or not at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitFailure {
    /// Why it did not go through.
    pub error: StoreError,
    /// What it wrote before it stopped.
    pub cleanup: LegacyCleanup,
}

/// What one attempt at a change came to.
///
/// A failure is a value here rather than an error, because the caller that
/// asked for the change is the one that has to report what it left behind, and
/// an error the `?` operator can carry away is one that arrives without it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitAttempt {
    /// The store answered.
    Answered(CommitOutcome),
    /// It did not go through.
    Failed(CommitFailure),
}

/// A change that did not go through, and what it left behind on the way.
///
/// Carried separately from [`StoreError`] because a change that stopped after
/// writing its snapshots leaves paths a person may need, and an error type
/// every caller matches on is not where those belong.
struct FailedCommit {
    /// Why it did not go through.
    error: StoreError,
    /// What it wrote before it stopped.
    cleanup: LegacyCleanup,
}

impl From<StoreError> for FailedCommit {
    fn from(error: StoreError) -> Self {
        Self {
            error,
            cleanup: LegacyCleanup::default(),
        }
    }
}

/// The capabilities changing a settings file needs from the machine.
///
/// Three, and all of them are reasons a change is not a pure function of the
/// bytes: when a copy was taken, how long to wait for somebody else, and what
/// makes a copy's name unguessable.
#[derive(Clone)]
pub struct StoreHost {
    /// When a copy is taken, and how long a wait has run.
    clock: Arc<dyn Clock>,
    /// How to wait between attempts at a busy lock.
    timer: Arc<dyn Timer>,
    /// Where the unguessable half of a copy's name comes from.
    entropy: Arc<dyn Entropy>,
}

impl StoreHost {
    /// The capabilities a settings change needs.
    #[must_use]
    pub const fn new(clock: Arc<dyn Clock>, timer: Arc<dyn Timer>, entropy: Arc<dyn Entropy>) -> Self {
        Self { clock, timer, entropy }
    }
}

/// The settings file, and the durable home it lives in.
///
/// A store that was opened read-only against a home that is not there still
/// answers, because reading settings is something the runtime does before it knows
/// whether it will be allowed to write any: [`Availability::ReadOnlyAbsent`] is
/// an answer and not a failure.
pub struct Store {
    /// The profile's durable home, unless there is nothing to hold.
    home: Option<PrivateStore>,
    /// Where that home is, for the paths shown to a person.
    display_root: PathBuf,
    /// What this store can do.
    availability: Availability,
    /// What it was opened for.
    mode: OpenMode,
    /// What the machine gives a change that has to be written.
    host: StoreHost,
    /// Where the trace lines about settings go.
    tracer: Tracer,
    /// What the last change to stop mid-way left behind.
    last_failure_cleanup: LegacyCleanup,
}

impl Store {
    /// A store for a profile whose durable home is not there, and will not be.
    #[must_use]
    pub fn read_only_absent(display_root: impl Into<PathBuf>, host: StoreHost) -> Self {
        Self {
            home: None,
            display_root: display_root.into(),
            availability: Availability::ReadOnlyAbsent,
            mode: OpenMode::ReadOnly,
            host,
            tracer: Tracer::disabled(),
            last_failure_cleanup: LegacyCleanup::default(),
        }
    }

    /// Records what this store does under the given trace.
    #[must_use]
    pub fn with_tracer(mut self, tracer: Tracer) -> Self {
        self.tracer = tracer;
        self
    }

    /// A store over a profile's durable home that is already open.
    ///
    /// Opened writable, the directory is forced to `0700` and then confirmed, so
    /// a home something else has widened is closed rather than written into.
    /// Opened read-only it is not touched, but a home anyone but its owner can
    /// write is still refused: what the runtime would read out of it is not the runtime's.
    ///
    /// # Errors
    ///
    /// [`StoreError::PathUnsafe`] when the home is not a directory,
    /// [`StoreError::PermissionsUnsupported`] when it cannot be held to its
    /// owner.
    pub async fn open(
        home: Arc<dyn PrivateDirHandle>,
        display_root: impl Into<PathBuf>,
        mode: OpenMode,
        host: StoreHost,
    ) -> Result<Self, StoreError> {
        if matches!(mode, OpenMode::Writable) {
            home.set_permissions(Mode::PRIVATE_DIR)
                .await
                .map_err(|_| StoreError::PermissionsUnsupported)?;
        }

        let stat = home.stat().await?;
        if !matches!(stat.kind, FileKind::Directory) {
            return Err(StoreError::PathUnsafe);
        }
        match mode {
            OpenMode::Writable if !stat.is_private_dir() => {
                return Err(StoreError::PermissionsUnsupported);
            }
            OpenMode::ReadOnly if stat.mode.is_writable_by_group_or_other() => {
                return Err(StoreError::PermissionsUnsupported);
            }
            _ => {}
        }

        Ok(Self {
            home: Some(PrivateStore::new(home)),
            display_root: display_root.into(),
            availability: Availability::Writable,
            mode,
            host,
            tracer: Tracer::disabled(),
            last_failure_cleanup: LegacyCleanup::default(),
        })
    }

    /// A store over the profile inside an already-open home directory.
    ///
    /// The profile directory is made when a writable store asks for one and is
    /// not there, and the home directory is synced afterwards, because a
    /// directory nobody has synced is a directory that can be gone again after
    /// a power cut. A read-only store makes nothing: somebody who has never
    /// configured anything gets [`Availability::ReadOnlyAbsent`], which is an
    /// answer rather than a failure.
    ///
    /// Opening an absolute path is the native host's, so a caller that finds no home directory
    /// calls [`Store::read_only_absent`] itself, and this is only about the profile inside one.
    ///
    /// # Errors
    ///
    /// [`StoreError::PathUnsafe`] when something that is not a directory is
    /// using the profile's name, and whatever [`Store::open`] raises about the
    /// profile directory once it is open.
    pub async fn from_home(
        home_dir: &dyn PrivateDirHandle,
        home_path: impl AsRef<Path>,
        mode: OpenMode,
        host: StoreHost,
    ) -> Result<Self, StoreError> {
        Self::from_profile(home_dir, &Profile::in_home(home_path), mode, host).await
    }

    /// Opens a selected profile through its already-open parent directory.
    ///
    /// # Errors
    /// Returns an error for an unsafe profile leaf or private storage failure.
    pub async fn from_profile(
        parent: &dyn PrivateDirHandle,
        profile: &Profile,
        mode: OpenMode,
        host: StoreHost,
    ) -> Result<Self, StoreError> {
        if !profile.root().is_absolute() && !profile.root().to_str().is_some_and(|root| root.starts_with('/')) {
            return Err(StoreError::PathUnsafe);
        }
        let name = profile
            .root()
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| LeafName::new(name).ok())
            .ok_or(StoreError::PathUnsafe)?;
        let profile_root = profile.root().to_path_buf();
        let home_dir = parent;

        let durable = match mode {
            OpenMode::ReadOnly => match home_dir.open_child_dir(&name).await {
                Ok(Some(handle)) => handle,
                Ok(None) => return Ok(Self::read_only_absent(profile_root, host)),
                Err(HostFailureError::Symlink | HostFailureError::WrongKind) => {
                    return Err(StoreError::PathUnsafe);
                }
                Err(failure) => return Err(StoreError::Host(failure)),
            },
            OpenMode::Writable => match home_dir.open_or_create_child_dir(&name, Mode::PRIVATE_DIR).await {
                Ok(opened) => {
                    if opened.was_created() {
                        home_dir.sync().await?;
                    }
                    opened.into_handle()
                }
                Err(HostFailureError::Symlink | HostFailureError::WrongKind) => {
                    return Err(StoreError::PathUnsafe);
                }
                Err(failure) => return Err(StoreError::Host(failure)),
            },
        };

        Self::open(durable, profile_root, mode, host).await
    }

    /// What this store can do.
    #[must_use]
    pub const fn availability(&self) -> Availability {
        self.availability
    }

    /// What it was opened for.
    #[must_use]
    pub const fn mode(&self) -> OpenMode {
        self.mode
    }

    /// Where the durable home is, for the paths shown to a person.
    #[must_use]
    pub fn display_root(&self) -> &Path {
        &self.display_root
    }

    /// The durable home, for the callers that write through it.
    #[must_use]
    pub const fn home(&self) -> Option<&PrivateStore> {
        self.home.as_ref()
    }

    /// The settings file, and whether it is one the runtime can act on.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the file cannot be read at all. A file that is there
    /// and unreadable *as settings* is not an error: it is
    /// [`PrimaryLoad::Invalid`], which is what lets a caller keep a copy of it
    /// before writing over it.
    pub async fn load_primary(&self) -> Result<PrimaryLoad, StoreError> {
        Ok(match self.load_raw_primary().await?.0 {
            RawPrimary::Absent => PrimaryLoad::Absent,
            RawPrimary::Oversized => PrimaryLoad::Oversized,
            RawPrimary::Bytes(bytes) => match serde_json::from_slice::<serde_json::Value>(&bytes) {
                Ok(serde_json::Value::Object(_)) => PrimaryLoad::Valid(bytes),
                _ => PrimaryLoad::Invalid,
            },
        })
    }

    /// The settings file's bytes, with nothing asked of them, and whether a
    /// link had to be followed to reach them.
    ///
    /// Settings are the one file in the profile a person is expected to keep somewhere of their
    /// own and link into place, so a link here is theirs rather than something planted, and it
    /// is followed. The checks below then land on the file the link reaches, which is the file
    /// being read.
    async fn load_raw_primary(&self) -> Result<(RawPrimary, Reached), StoreError> {
        let Some(home) = self.home.as_ref() else {
            return Ok((RawPrimary::Absent, Reached::Directly));
        };
        let name = LeafName::new(PRIMARY_NAME).expect("a static file name");

        let (file, reached) = match home.handle().open_child_file(&name).await {
            Ok(Some(file)) => (file, Reached::Directly),
            Ok(None) => return Ok((RawPrimary::Absent, Reached::Directly)),
            Err(HostFailureError::Symlink) => match home.handle().open_linked_child_file(&name).await {
                Ok(Some(file)) => (file, Reached::ThroughLink),
                Ok(None) => return Ok((RawPrimary::Absent, Reached::ThroughLink)),
                Err(HostFailureError::WrongKind) => return Err(StoreError::PathUnsafe),
                Err(failure) => return Err(StoreError::Host(failure)),
            },
            Err(HostFailureError::WrongKind) => {
                return Err(StoreError::PathUnsafe);
            }
            Err(failure) => return Err(StoreError::Host(failure)),
        };

        if matches!(self.mode, OpenMode::Writable) {
            file.set_permissions(Mode::PRIVATE_FILE)
                .await
                .map_err(|_| StoreError::PermissionsUnsupported)?;
        }
        let stat = file.stat().await?;
        if !stat.is_lone_file() {
            return Err(StoreError::PathUnsafe);
        }
        match self.mode {
            OpenMode::Writable if !stat.is_private_file() => {
                return Err(StoreError::PermissionsUnsupported);
            }
            OpenMode::ReadOnly if stat.mode.is_writable_by_group_or_other() => {
                return Err(StoreError::PermissionsUnsupported);
            }
            _ => {}
        }

        match file.read_all(MAX_SETTINGS_BYTES).await {
            Ok(bytes) => Ok((RawPrimary::Bytes(bytes), reached)),
            Err(HostFailureError::TooLarge) => Ok((RawPrimary::Oversized, reached)),
            Err(failure) => Err(StoreError::Host(failure)),
        }
    }

    /// The newest saved copy that still holds something the runtime could load.
    ///
    /// Offered to a person whose settings file has gone bad, so a copy that is
    /// itself unreadable is no use and is passed over rather than named. The
    /// answer is a display path, because what the person does with it is read it
    /// or copy it back by hand.
    ///
    /// # Errors
    ///
    /// [`StoreError::PathUnsafe`] when something other than a directory holds
    /// the backups name.
    pub async fn newest_valid_backup_path(&self) -> Result<Option<PathBuf>, StoreError> {
        let Some(home) = self.home.as_ref() else {
            return Ok(None);
        };
        let directory = LeafName::new(Profile::BACKUPS_DIR).expect("a static directory name");
        let backups = match home.handle().open_child_dir(&directory).await {
            Ok(Some(dir)) => dir,
            Ok(None) => return Ok(None),
            Err(HostFailureError::Symlink | HostFailureError::WrongKind) => {
                return Err(StoreError::PathUnsafe);
            }
            Err(failure) => return Err(StoreError::Host(failure)),
        };

        let mut names: Vec<LeafName> = backups
            .children()
            .await?
            .into_iter()
            .filter(|name| name.as_str().starts_with(CopyKind::Backup.prefix()) && taken_at(name.as_str()).is_some())
            .collect();
        names.sort_by(|left, right| saved_order(left.as_str(), right.as_str()));

        for name in names {
            let Some(stat) = backups.stat_child(&name).await.ok().flatten() else {
                continue;
            };
            if !stat.is_lone_file() {
                continue;
            }
            let Ok(Some(file)) = backups.open_child_file(&name).await else {
                continue;
            };
            let Ok(bytes) = file.read_all(MAX_SETTINGS_BYTES).await else {
                continue;
            };
            if !matches!(
                serde_json::from_slice::<serde_json::Value>(&bytes),
                Ok(serde_json::Value::Object(_))
            ) {
                continue;
            }
            return Ok(Some(self.display_root.join(Profile::BACKUPS_DIR).join(name.as_str())));
        }
        Ok(None)
    }

    /// Changes what follows the person.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the change could not be written. See
    /// [`StoreError::CommitIndeterminate`] for the one case where the file may
    /// hold the change anyway.
    pub async fn apply_user_patch(&mut self, patch: UserSettingsPatch) -> Result<CommitOutcome, StoreError> {
        self.apply_mutation(SettingsMutation::User(patch)).await
    }

    /// Saves one admitted generic preference through the ordinary atomic settings commit.
    ///
    /// # Errors
    /// Returns the same durable publication errors as [`Self::apply_user_patch`].
    pub async fn apply_config_setting(
        &mut self,
        mutation: crate::settings_registry::ConfigSettingMutation,
    ) -> Result<CommitOutcome, StoreError> {
        self.apply_mutation(SettingsMutation::ConfigSetting(mutation)).await
    }

    /// Changes the saved permission rules.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the change could not be written.
    pub async fn apply_permission_patch(&mut self, mutation: PermissionMutation) -> Result<CommitOutcome, StoreError> {
        self.apply_mutation(SettingsMutation::Permission(mutation)).await
    }

    /// Changes a workspace's additional directories.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the change could not be written.
    pub async fn apply_workspace_directory_patch(
        &mut self,
        mutation: WorkspaceDirectoryMutation,
    ) -> Result<CommitOutcome, StoreError> {
        self.apply_mutation(SettingsMutation::WorkspaceDirectory(mutation))
            .await
    }

    /// Changes which workspace MCP servers are trusted.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the change could not be written.
    pub async fn apply_project_mcp_mutation(
        &mut self,
        mutation: ProjectMcpMutation,
    ) -> Result<CommitOutcome, StoreError> {
        self.apply_mutation(SettingsMutation::ProjectMcp(mutation)).await
    }

    /// Changes which workspace language servers are trusted.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the change could not be written.
    pub async fn apply_language_server_trust(
        &mut self,
        mutation: crate::settings_patch::LanguageServerTrustMutation,
    ) -> Result<CommitOutcome, StoreError> {
        self.apply_mutation(SettingsMutation::LanguageServerTrust(mutation))
            .await
    }

    /// Changes what follows the person, keeping what a failure left behind.
    ///
    /// This is [`Self::apply_user_patch`] with the cleanup already collected,
    /// for the caller that means to report it either way.
    pub async fn attempt_user_patch(&mut self, patch: UserSettingsPatch) -> CommitAttempt {
        match self.apply_user_patch(patch).await {
            Ok(outcome) => CommitAttempt::Answered(outcome),
            Err(error) => CommitAttempt::Failed(CommitFailure {
                error,
                cleanup: self.take_failure_cleanup(),
            }),
        }
    }

    /// Changes which workspace MCP servers are trusted, keeping what a failure
    /// left behind.
    pub async fn attempt_project_mcp_mutation(&mut self, mutation: ProjectMcpMutation) -> CommitAttempt {
        match self.apply_project_mcp_mutation(mutation).await {
            Ok(outcome) => CommitAttempt::Answered(outcome),
            Err(error) => CommitAttempt::Failed(CommitFailure {
                error,
                cleanup: self.take_failure_cleanup(),
            }),
        }
    }

    /// What the last change to stop mid-way left behind, taken once.
    ///
    /// A change that reports [`StoreError::CommitIndeterminate`] may already
    /// have moved settings and written the copies of what they held. Those
    /// paths are the only way back to them, so they are kept here until
    /// somebody comes for them rather than lost with the error.
    pub fn take_failure_cleanup(&mut self) -> LegacyCleanup {
        std::mem::take(&mut self.last_failure_cleanup)
    }

    /// Applies one change, and records what it came to.
    async fn apply_mutation(&mut self, mutation: SettingsMutation) -> Result<CommitOutcome, StoreError> {
        self.last_failure_cleanup = LegacyCleanup::default();
        match self.commit(&mutation).await {
            Ok(outcome) => Ok(outcome),
            Err(failure) => {
                self.last_failure_cleanup = failure.cleanup;
                let operation = mutation.operation();
                let scope = mutation.scope().label();
                let mutation_mode = mutation.mutation_mode().label();
                let error = failure.error.name();
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "settings operation={operation} path_category=user_settings scope={scope} \
                     mutation_mode={mutation_mode} outcome=failed error={error}"
                );
                Err(failure.error)
            }
        }
    }

    /// Reads, changes and writes back the settings file, alone with it.
    ///
    /// Alone is the lock, and the lock is not enough: a runtime built against a
    /// host without advisory locks would hold nothing, so the read is
    /// fingerprinted and checked again on either side of taking the backup. A
    /// file that moved underneath is not written over, it is read again.
    ///
    /// A file reached through a link is written in place rather than replaced
    /// by rename, so the link is left standing.
    async fn commit(&self, mutation: &SettingsMutation) -> Result<CommitOutcome, FailedCommit> {
        let operation = mutation.operation();
        let scope = mutation.scope().label();
        let mutation_mode = mutation.mutation_mode().label();

        if !matches!(self.mode, OpenMode::Writable) {
            return Err(StoreError::Unavailable.into());
        }
        let Some(home) = self.home.as_ref() else {
            return Err(StoreError::Unavailable.into());
        };
        if mutation.is_empty() {
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "settings operation={operation} path_category=user_settings scope={scope} \
                 mutation_mode={mutation_mode} outcome=unchanged error=none"
            );
            return Ok(CommitOutcome::Unchanged);
        }

        let lock_name = LeafName::new(LOCK_NAME).expect("a static file name");
        let cancel = CancelToken::new();
        let _lock = home
            .lock(&lock_name, LOCK_DEADLINE, &*self.host.clock, &*self.host.timer, &cancel)
            .await
            .map_err(|error| match error {
                LockError::Busy | LockError::Cancelled => StoreError::LockBusy,
                LockError::Unsupported => StoreError::LockUnsupported,
                LockError::Unavailable(durable) => StoreError::from(durable),
            })?;

        let primary = LeafName::new(PRIMARY_NAME).expect("a static file name");
        for _ in 0..COMMIT_ATTEMPTS {
            let (existing, reached) = self.settled_primary().await?;
            let original = fingerprint(existing.as_deref());

            let mut root = match existing.as_deref() {
                Some(bytes) => match serde_json::from_slice::<Value>(bytes) {
                    Ok(root @ Value::Object(_)) => root,
                    _ => {
                        self.copy_corrupt_best_effort(bytes).await;
                        return Err(StoreError::InvalidFormat.into());
                    }
                },
                None => Value::Object(serde_json::Map::new()),
            };

            let application = apply_mutation_to_root(&mut root, mutation).map_err(StoreError::Document)?;
            if !application.changed {
                trace_log!(
                    self.tracer,
                    TRACE_SCOPE,
                    "settings operation={operation} path_category=user_settings scope={scope} \
                     mutation_mode={mutation_mode} outcome=unchanged error=none"
                );
                return Ok(CommitOutcome::Unchanged);
            }

            let candidate = render_document(&root);
            if candidate.len() > MAX_SETTINGS_BYTES {
                return Err(StoreError::TooLarge.into());
            }
            validate_candidate(&candidate, mutation).map_err(StoreError::Invalid)?;

            let recovery_paths = self
                .write_migration_snapshots(application.migration_fields, existing.as_deref())
                .await
                .map_err(|_| StoreError::MigrationSnapshotFailed)?;

            if fingerprint(self.settled_primary().await?.0.as_deref()) != original {
                continue;
            }
            if let Some(bytes) = existing.as_deref() {
                self.create_backup_best_effort(bytes).await;
            }
            if fingerprint(self.settled_primary().await?.0.as_deref()) != original {
                continue;
            }

            let cleanup = LegacyCleanup {
                fields_removed: application.legacy_fields_removed,
                workspaces_changed: application.legacy_workspaces_changed,
                recovery_paths,
            };
            let published = match reached {
                Reached::Directly => home.replace(&primary, candidate.as_bytes()).await,
                Reached::ThroughLink => home.write_through_link(&primary, candidate.as_bytes()).await,
            };
            match published {
                Ok(()) => {}
                Err(DurableError::Indeterminate(_)) => {
                    return Err(FailedCommit {
                        error: StoreError::CommitIndeterminate,
                        cleanup,
                    });
                }
                Err(DurableError::NotWritten(_)) => {
                    return Err(StoreError::CommitFailed.into());
                }
                Err(other) => return Err(StoreError::from(other).into()),
            }

            let legacy_fields_removed = cleanup.fields_removed;
            let legacy_workspaces_changed = cleanup.workspaces_changed;
            let migration_snapshots_written = cleanup.recovery_paths.len();
            let permission_rules_removed = application.permission_rules_removed;
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "settings operation={operation} path_category=user_settings scope={scope} \
                 mutation_mode={mutation_mode} outcome=committed \
                 legacy_fields_removed={legacy_fields_removed} \
                 legacy_workspaces_changed={legacy_workspaces_changed} \
                 migration_snapshots_written={migration_snapshots_written} \
                 permission_rules_removed={permission_rules_removed} error=none"
            );
            return Ok(CommitOutcome::Committed(CommittedSettings {
                scope: mutation.scope(),
                cleanup,
                permission_rules_removed,
                authority_reduced: application.authority_reduced,
            }));
        }
        Err(StoreError::ConcurrentModification.into())
    }

    /// The settings file's bytes, where a file too large to be one is refused.
    ///
    /// [`Self::load_raw_primary`] reports oversized so a reader can say so.
    /// Nothing is written over a file the runtime cannot read all of, so here it is an
    /// error instead.
    async fn settled_primary(&self) -> Result<(Option<Vec<u8>>, Reached), StoreError> {
        let (raw, reached) = self.load_raw_primary().await?;
        match raw {
            RawPrimary::Absent => Ok((None, reached)),
            RawPrimary::Bytes(bytes) => Ok((Some(bytes), reached)),
            RawPrimary::Oversized => Err(StoreError::PrimaryTooLarge),
        }
    }

    /// Keeps what the file held before this change, if that can be done.
    ///
    /// Best effort, because refusing to make a change the runtime can make on the
    /// grounds that it could not keep a copy of what it is replacing would lose
    /// the change as well as the copy.
    async fn create_backup_best_effort(&self, bytes: &[u8]) {
        if let Err(error) = self.save_copy(CopyKind::Backup, bytes).await {
            let error = error.to_string();
            trace_log!(self.tracer, TRACE_SCOPE, "settings backup skipped err={error}");
        }
    }

    /// Keeps a settings file nobody could read, if that can be done.
    async fn copy_corrupt_best_effort(&self, bytes: &[u8]) {
        if let Err(error) = self.save_copy(CopyKind::Corrupt, bytes).await {
            let error = error.to_string();
            trace_log!(self.tracer, TRACE_SCOPE, "settings corrupt copy skipped err={error}");
        }
    }

    /// Writes one saved copy of these bytes.
    async fn save_copy(&self, kind: CopyKind, bytes: &[u8]) -> Result<(), StoreError> {
        let Some(home) = self.home.as_ref() else {
            return Err(StoreError::Unavailable);
        };
        save_copy(home, kind, bytes, &*self.host.clock, &*self.host.entropy)
            .await
            .map_err(|error| match error {
                crate::settings_backups::CopyError::Durable(durable) => StoreError::from(durable),
                crate::settings_backups::CopyError::Host(failure) => StoreError::Host(failure),
                crate::settings_backups::CopyError::Exhausted(_) => StoreError::TooLarge,
            })
    }

    /// Copies aside every preference this change is about to move.
    ///
    /// One file per preference, so a move that goes wrong for one leaves the
    /// others recoverable, and the whole change is refused if any of them
    /// cannot be written: moving a preference nobody kept a copy of is how a
    /// person loses one.
    async fn write_migration_snapshots(
        &self,
        fields: MigrationFields,
        existing: Option<&[u8]>,
    ) -> Result<Vec<PathBuf>, StoreError> {
        if fields.is_empty() {
            return Ok(Vec::new());
        }
        let bytes = existing.ok_or(StoreError::InvalidFormat)?;
        let Some(home) = self.home.as_ref() else {
            return Err(StoreError::Unavailable);
        };
        let directory = LeafName::new(Profile::BACKUPS_DIR).expect("a static directory name");
        let backups = home.child(&directory).await?;

        let mut paths = Vec::new();
        for field in UserPreferenceField::ALL {
            if !fields.contains(field) {
                continue;
            }
            let name = field.snapshot_name();
            let leaf = LeafName::new(name).expect("a static file name");
            backups.replace(&leaf, bytes).await?;
            paths.push(self.display_root.join(Profile::BACKUPS_DIR).join(name));
        }
        Ok(paths)
    }
}

/// Applies one change to a parsed settings document.
fn apply_mutation_to_root(root: &mut Value, mutation: &SettingsMutation) -> Result<PatchApplication, DocumentError> {
    let retired_removed = if matches!(mutation, SettingsMutation::ConfigSetting(_)) {
        false
    } else {
        remove_retired_presentation_settings(root)
    };
    let mut application = match mutation {
        SettingsMutation::User(patch) => apply_user_patch(root, patch),
        SettingsMutation::ConfigSetting(mutation) => mutation
            .apply(root)
            .map(|changed| PatchApplication {
                changed,
                ..PatchApplication::default()
            })
            .map_err(DocumentError::from),
        SettingsMutation::WorkspaceDirectory(mutation) => apply_workspace_directory_mutation(root, mutation),
        SettingsMutation::Permission(mutation) => apply_permission_mutation(root, mutation),
        SettingsMutation::ProjectMcp(mutation) => apply_project_mcp_mutation(root, mutation),
        SettingsMutation::LanguageServerTrust(mutation) => {
            crate::settings_document::apply_language_server_trust(root, mutation)
        }
    }?;
    application.changed |= retired_removed;
    Ok(application)
}

#[cfg(test)]
mod tests;
