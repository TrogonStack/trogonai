//! The private state one profile's terminal sessions are filed under.
//!
//! `DurableSession` is a separate slice, now available here: this file also
//! tracks every durable session presently open (`register_resident`,
//! `unregister_resident`, `resident_by_id`, `release_terminal`), opens a
//! capability onto another session's directory, and reloads or mints the
//! authority claims a caller presents against a terminal. What the
//! reference keeps on `ProfileStore` besides that (`mutex`,
//! `process_provider`) has no place here: `process_provider`, like every
//! other capacity/entropy/timer/clock dependency, is passed to the methods
//! that need it rather than stored, matching this crate's
//! dependency-injection convention.
//!
//! # Resident aliasing

#![cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the store that runs, a later slice, is the only caller that \
                  opens a capability on a terminal's owner or reloads authority \
                  through one; this module-scoped expectation stays fulfilled \
                  as long as any one item under it is still uncalled, so it \
                  must come out in the same change that wires the store's \
                  persistence path to them, not be trimmed item by item"
    )
)]

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use futures_util::lock::Mutex;

use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_host::private_state::{DurableError, LeafName, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, Entropy, PrivateDirHandle, PrivateRoots, PrivateStateError, Timer};
use trogonai_harness_session::child_store::{
    ChildStoreError, ManagedChildKind, ManagedName, Mode, SessionChildCapability,
};
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{Profile, SessionId};

use crate::attention::ActorRole;
use crate::authority::{
    AllowedControls, AuthorityClaim, AuthorityGeneration, InvalidAuthorityGrantError, OwnerCatalogAuthorityClaim,
    OwnerCatalogPrincipal, OwnerCatalogProof, Principal, TerminalLifetime, TransportRole,
};
use crate::lifecycle::Lifecycle;
use crate::operation::HeldClaim;
use crate::recovery::{self, Disposition, HostEvidence, RecordEvidence, RecoveryFacts};
use crate::result::SessionFacts;
use crate::shell::Backend;
use crate::text::{AbsolutePath, AuthorityText, NotAbsolutePathError};

use super::CHECKPOINT_HEADER_BYTES;
use super::artifact_cleanup::cleanup_session_artifacts;
use super::authority_store::{
    LoadAuthorityError, LoadOwnerCatalogAuthorityError, load_authority, load_owner_catalog_authority,
    write_owner_catalog_authority,
};
use super::checkpoint_file::checkpoint_reserve_bytes;
use super::durable_session::{
    DurableSession, OwnerCatalogVerifier, StoreError, facts_from_record, is_definitive_recovery_authority_error,
};
use super::eviction::{CandidateList, EvictionClass, PayloadCandidate, choose_eviction, is_live};
use super::failure::{CloseRecoveryErrorClass, CloseRecoveryFault, classify_close_recovery_error};
use super::naming::{is_payload_artifact_name, record_name, terminal_id_from_record_name};
use super::options::Options;
use super::owner_identity::{OwnerIdentity, OwnerLiveness, ReconcilingOwner};
use super::proof::{
    Authorization, InvalidAuthorityRecordError, InvalidOwnerCatalogClaimError, catalog_authorization,
    owner_catalog_key, owner_catalog_scope_matches, proof_verifier, verify_owner_catalog_authority,
};
use super::proof_store::{ReadProofError, read_owner_catalog_proof, read_proof, write_owner_catalog_proof};
use super::record_store::{LoadRecordError, SaveRecordError, load_record};
use super::recovery_evidence::{checkpoint_evidence_for, process_evidence_for};
use super::takeover_reconciliation::reconcile_takeover_owner_record;

use crate::store::constants::{LEGACY_FILE_SLACK_BYTES, OWNER_CATALOG_LOCK_TIMEOUT, OWNER_CATALOG_PROOF_ATTEMPTS};

/// Which of a durable session's branches an opened capability reaches.
///
/// A caller either wants the terminal state a session keeps for others, or the holder proofs it
/// keeps for itself; the two never mean the same directory, so a named choice reads better than
/// a bare `true`/`false` at every call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum CapabilityRoute {
    /// Host-owned terminal records and payloads. Holder proofs stay out of
    /// reach through this route.
    State,
    /// Holder proofs kept in the owning durable session. Host-owned terminal
    /// state stays out of reach through this route.
    Proofs,
}

/// Why a profile store could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum OpenProfileStoreError {
    /// The options handed in do not make sense together.
    #[error(transparent)]
    Options(#[from] super::options::InvalidStoreOptionsError),
    /// The home directory could not be opened from an absolute path.
    #[error(transparent)]
    Root(#[from] PrivateStateError),
    /// `.trogonai-agent` or `.trogonai-agent/sessions` could not be opened or created privately.
    #[error(transparent)]
    Directory(#[from] DurableError),
}

/// The private state one profile's terminal sessions are filed under.
///
/// See the module doc's "Resident aliasing" section.
pub struct ProfileStore {
    /// The profile's `.trogonai-agent/sessions` directory, holding one subdirectory per
    /// durable session.
    sessions_dir: Arc<dyn PrivateDirHandle>,
    /// Where this profile's sessions live, for display and for building the
    /// path a terminal's owner-catalog display path is under.
    profile: Profile,
    /// How this store is configured to run.
    options: Options,
    /// Every durable session presently open, keyed by its own session id.
    residents: HashMap<SessionId, Rc<Mutex<dyn ResidentDurable>>>,
}

/// Whoever presently owns a [`DurableSession`] a [`ProfileStore`] tracks as a
/// resident: this crate's `Session` (`native_session/session.rs`) once a
/// terminal is live, or a bare [`DurableSession`] reified straight off disk
/// for the duration of one [`ProfileStore::open_terminal`] call.
///
/// See the module doc's "Resident aliasing" section for why [`Self::residents`]
/// holds this behind an `Rc<futures_util::lock::Mutex<_>>` rather than the
/// `DurableSession` itself.
pub(crate) trait ResidentDurable {
    fn durable_mut(&mut self) -> &mut DurableSession;
    fn durable(&self) -> &DurableSession;
}

impl ResidentDurable for DurableSession {
    fn durable_mut(&mut self) -> &mut DurableSession {
        self
    }

    fn durable(&self) -> &DurableSession {
        self
    }
}

/// A recovered terminal that was not kept, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecoveryDiagnostic {
    pub(crate) owner_session_id: SessionId,
    pub(crate) terminal_session_id: SessionId,
    pub(crate) reason: String,
}

/// Every durable session [`ProfileStore::recover`] decided to keep, and a
/// diagnostic for every one it did not, or repaired along the way.
#[derive(Debug, Default)]
pub(crate) struct RecoveredList {
    pub(crate) sessions: Vec<DurableSession>,
    pub(crate) diagnostics: Vec<RecoveryDiagnostic>,
}

/// How [`ProfileStore::recover_owner`] treats what it finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReconcileScope {
    /// The startup pass over every owner: one session's failure is a
    /// diagnostic for that session, and live tmux sessions are handed to
    /// tmux recovery.
    Profile,
    /// One authorized owner: the first failure is the caller's, and live
    /// tmux sessions are left to the startup pass that can adopt them.
    Owner,
}

/// What one [`ProfileStore::recover_owner`] pass is reconciling, and on
/// whose behalf.
struct OwnerPass<'a> {
    owner_id: &'a SessionId,
    reconciler: &'a ReconcilingOwner,
    scope: ReconcileScope,
    held_elsewhere: &'a dyn Fn(&SessionId) -> bool,
    now: UnixMillis,
    processes: &'a dyn BackgroundProcesses,
}

impl RecoveredList {
    pub(crate) fn append_diagnostic(
        &mut self,
        owner_session_id: &SessionId,
        terminal_session_id: &SessionId,
        reason: impl Into<String>,
    ) {
        self.diagnostics.push(RecoveryDiagnostic {
            owner_session_id: owner_session_id.clone(),
            terminal_session_id: terminal_session_id.clone(),
            reason: reason.into(),
        });
    }
}

/// Why [`ProfileStore::open_existing`] could not resume a session.
#[derive(Debug, thiserror::Error)]
#[allow(missing_docs)]
pub enum OpenExistingError {
    #[error(transparent)]
    Capability(#[from] ChildStoreError),
    #[error(transparent)]
    Load(#[from] LoadRecordError),
    #[error("terminal record names a different owner")]
    InvalidTerminalRecord,
}

/// Why [`ProfileStore::open_terminal`] could not resolve a resident.
#[derive(Debug, thiserror::Error)]
#[allow(missing_docs)]
pub enum OpenTerminalError {
    #[error("terminal session is already resident")]
    TerminalSessionResident,
    #[error("more than one owner names this terminal session")]
    DuplicateTerminalSession,
    #[error("no owner names this terminal session")]
    TerminalSessionNotFound,
    #[error(transparent)]
    Open(#[from] OpenExistingError),
    #[error(transparent)]
    Store(#[from] ChildStoreError),
}

/// Why [`ProfileStore::ensure_profile_capacity`] could not make room.
#[derive(Debug, thiserror::Error)]
pub(crate) enum EnsureProfileCapacityError {
    #[error(transparent)]
    Cleanup(#[from] RetryPendingCleanupsError),
    #[error(transparent)]
    Scan(#[from] ScanPayloadCandidatesError),
    #[error(transparent)]
    Open(#[from] OpenExistingError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("nothing left to evict still leaves the profile over budget")]
    CapacityExceeded,
}

/// Why [`ProfileStore::retry_pending_cleanups`] could not finish.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RetryPendingCleanupsError {
    #[error(transparent)]
    Store(#[from] ChildStoreError),
    #[error(transparent)]
    Session(#[from] StoreError),
}

/// Why [`ProfileStore::scan_payload_candidates`] could not finish.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ScanPayloadCandidatesError {
    #[error(transparent)]
    Store(#[from] ChildStoreError),
    #[error("running total of payload bytes overflowed")]
    CapacityExceeded,
}

/// Why [`ProfileStore::recover`] could not finish.
#[derive(Debug, thiserror::Error)]
#[allow(missing_docs)]
pub enum RecoverError {
    #[error(transparent)]
    Store(#[from] ChildStoreError),
    #[error(transparent)]
    Session(#[from] StoreError),
}

/// [`StoreError`]'s own close-recovery fault, for
/// [`classify_close_recovery_error`].
///
/// No `StoreError` variant exists yet for a stream that ran too long, so this never produces
/// [`CloseRecoveryFault::StreamTooLong`]; see `failure.rs`'s own doc comment for that
/// pre-existing gap.
fn close_recovery_fault(error: &StoreError) -> CloseRecoveryFault {
    match error {
        StoreError::InvalidCloseTransaction => CloseRecoveryFault::InvalidCloseTransaction,
        _ => CloseRecoveryFault::Other,
    }
}

/// Evicts `class`'s share of `session`'s stored payload.
///
/// A small wrapper around [`DurableSession`]'s three narrow eviction
/// methods, so [`ProfileStore::ensure_profile_capacity`] can dispatch on
/// [`EvictionClass`] once rather than at each of its two call sites.
async fn evict(session: &mut DurableSession, class: EvictionClass) -> Result<(), StoreError> {
    match class {
        EvictionClass::CompletedOutput => session.evict_completed_output().await,
        EvictionClass::CompletedCheckpoint => session.evict_completed_checkpoint().await,
        EvictionClass::LiveCoveredJournal => session.evict_live_covered_journals().await,
    }
}

impl ProfileStore {
    /// Opens `home`'s `.trogonai-agent/sessions` directory as a profile store, creating
    /// the private directories along the way that are not there yet.
    ///
    /// # Errors
    ///
    /// [`OpenProfileStoreError::Options`] when `options` do not make sense
    /// together, [`OpenProfileStoreError::Root`] when `home` cannot be opened
    /// from an absolute path, and [`OpenProfileStoreError::Directory`] when
    /// `.trogonai-agent` or `.trogonai-agent/sessions` could not be opened or created privately.
    pub async fn open(
        roots: &dyn PrivateRoots,
        home: &std::path::Path,
        options: Options,
    ) -> Result<Self, OpenProfileStoreError> {
        Self::open_profile(roots, &Profile::in_home(home), options).await
    }

    /// Opens terminal sessions within an explicitly selected profile.
    ///
    /// # Errors
    /// Returns an error for invalid options or unsafe private storage.
    pub async fn open_profile(
        roots: &dyn PrivateRoots,
        profile: &Profile,
        options: Options,
    ) -> Result<Self, OpenProfileStoreError> {
        options.validate()?;
        let parent = trogonai_harness_host::private_root::open_profile_parent(roots, profile, true)
            .await?
            .ok_or(trogonai_harness_host::private_root::PrivateStateError::Host(
                trogonai_harness_host::HostFailureError::NotFound,
            ))?;
        let home = PrivateStore::new(parent).with_profile(profile)?;
        let trogonai_dir = home.child(&home.profile_directory()).await?;
        let sessions_dir = trogonai_dir
            .child(&const { LeafName::from_static(Profile::SESSIONS_DIR) })
            .await?;
        Ok(Self {
            sessions_dir: sessions_dir.handle().clone(),
            profile: profile.clone(),
            options,
            residents: HashMap::new(),
        })
    }

    /// How this store is configured to run.
    #[must_use]
    pub(crate) const fn options(&self) -> &Options {
        &self.options
    }

    /// Tracks `resident` as open under `session_id`.
    ///
    /// # Panics
    ///
    /// When a resident is already registered under `session_id`.
    pub(crate) fn register_resident(&mut self, session_id: SessionId, resident: Rc<Mutex<dyn ResidentDurable>>) {
        assert!(
            self.residents.insert(session_id, resident).is_none(),
            "a resident is already registered under this session id"
        );
    }

    /// Stops tracking whichever resident is filed under `session_id`, handing
    /// its handle back to the caller.
    ///
    /// Handing back the handle rather than the `DurableSession` it guards keeps this in step
    /// with [`Self::residents`]'s own element type: the `DurableSession` may still have another
    /// owner (a live `Session`) for as long as that owner keeps its own clone of the handle
    /// alive.
    pub(crate) fn unregister_resident(&mut self, session_id: &SessionId) -> Option<Rc<Mutex<dyn ResidentDurable>>> {
        self.residents.remove(session_id)
    }

    /// The resident presently open under `session_id`, if there is one, as a
    /// cloned handle onto the same lock-guarded owner [`Self::residents`]
    /// itself holds.
    fn resident_by_id(&self, session_id: &SessionId) -> Option<Rc<Mutex<dyn ResidentDurable>>> {
        self.residents.get(session_id).cloned()
    }

    /// Releases the resident open under `session_id`, dropping whatever it
    /// held.
    pub(crate) fn release_terminal(&mut self, session_id: &SessionId) {
        self.unregister_resident(session_id);
    }

    /// Undoes a start that recorded a session but whose child never ran,
    /// deleting whatever that start already wrote.
    ///
    /// # Errors
    ///
    /// Whatever [`DurableSession::into_unreleased_start`] refuses, and
    /// whatever stops a proofs capability from being opened for the
    /// session's owner.
    pub(crate) async fn rollback_unreleased_start(&mut self, session: DurableSession) -> Result<(), StoreError> {
        let (record, mut state) = session.into_unreleased_start()?;
        self.unregister_resident(&record.session_id);
        let mut proofs = self
            .open_capability(&record.owner_session_id, CapabilityRoute::Proofs)
            .await?;
        cleanup_partial_start(&mut state, &mut proofs, &record.session_id).await;
        Ok(())
    }

    /// Files every terminal an earlier runtime kept in a directory of its own
    /// under `legacy_root` beside the session that started it, so listing,
    /// recovery and owner reloads find it where they find every other
    /// terminal. Answers how many terminals were moved.
    ///
    /// A terminal whose record cannot be read, or whose owning session is no
    /// longer filed, is left where it is. Its record is copied last and its
    /// old files are removed only after every copy landed, so a move cut
    /// short is redone from the start the next time.
    pub async fn adopt_legacy_terminals(
        &self,
        legacy_root: Arc<dyn PrivateDirHandle>,
        legacy_display_root: &std::path::Path,
    ) -> usize {
        let Ok(leaves) = legacy_root.children().await else {
            return 0;
        };
        let mut adopted = 0;
        for leaf in leaves {
            let Ok(terminal_id) = SessionId::new(leaf.as_str()) else {
                continue;
            };
            let Ok(Some(dir)) = legacy_root.open_child_dir(&leaf).await else {
                continue;
            };
            let display = legacy_display_root.join(leaf.as_str());
            let Ok(mut legacy) = SessionChildCapability::init(dir, display.display().to_string(), Mode::Writable).await
            else {
                continue;
            };
            let Ok(record) = load_record(&mut legacy, &terminal_id).await else {
                continue;
            };
            let Ok(mut owner) = self.open_owner_session(&record.owner_session_id, Mode::Writable).await else {
                continue;
            };
            if move_legacy_terminal(&mut legacy, &mut owner, &terminal_id, &self.options)
                .await
                .is_ok()
            {
                adopted += 1;
            }
        }
        adopted
    }

    /// Opens `owner_session_id`'s own directory for a terminal it is starting,
    /// so the terminal's state and holder proof are filed where
    /// [`Self::open_capability`] later finds them.
    ///
    /// # Errors
    ///
    /// Same as [`Self::open_capability`].
    pub(crate) async fn open_owner_session(
        &self,
        owner_session_id: &SessionId,
        mode: Mode,
    ) -> Result<SessionChildCapability, ChildStoreError> {
        #[expect(
            clippy::expect_used,
            reason = "a session id is a leaf name trogonai will keep private state in"
        )]
        let leaf = LeafName::new(owner_session_id.as_str())
            .expect("a session id is a leaf name trogonai will keep private state in");
        let owner_dir = self
            .sessions_dir
            .open_child_dir(&leaf)
            .await?
            .ok_or(ChildStoreError::NotFound)?;
        let display_path = self
            .profile
            .sessions_dir()
            .join(owner_session_id.as_str())
            .display()
            .to_string();
        SessionChildCapability::init(owner_dir, display_path, mode).await
    }

    /// Opens a capability onto `owner_session_id`'s own directory, restricted
    /// to `route`.
    ///
    /// # Errors
    ///
    /// [`ChildStoreError::NotFound`] when no durable session is filed under
    /// `owner_session_id`, [`ChildStoreError::PathUnsafe`] when a symlink or a
    /// non-directory holds that name, and whatever else opening a restricted
    /// capability on it can fail with.
    pub(crate) async fn open_capability(
        &self,
        owner_session_id: &SessionId,
        route: CapabilityRoute,
    ) -> Result<SessionChildCapability, ChildStoreError> {
        #[expect(
            clippy::expect_used,
            reason = "a session id is a leaf name trogonai will keep private state in"
        )]
        let leaf = LeafName::new(owner_session_id.as_str())
            .expect("a session id is a leaf name trogonai will keep private state in");
        let owner_dir = self
            .sessions_dir
            .open_child_dir(&leaf)
            .await?
            .ok_or(ChildStoreError::NotFound)?;
        let display_path = self
            .profile
            .sessions_dir()
            .join(owner_session_id.as_str())
            .display()
            .to_string();
        match route {
            CapabilityRoute::State => {
                SessionChildCapability::init_terminal_state(owner_dir, display_path, Mode::Writable).await
            }
            CapabilityRoute::Proofs => {
                SessionChildCapability::init_terminal_proofs(owner_dir, display_path, Mode::Writable).await
            }
        }
    }

    /// Resumes `terminal_session_id`'s durable session from what
    /// `owner_session_id`'s own directory has on disk, without registering it
    /// as a resident.
    ///
    /// # Errors
    ///
    /// [`OpenExistingError::Capability`] when `owner_session_id`'s own
    /// directory cannot be opened as a capability, [`OpenExistingError::Load`]
    /// when no record is filed there for `terminal_session_id`, and
    /// [`OpenExistingError::InvalidTerminalRecord`] when the record that is
    /// filed there names a different owner.
    pub(crate) async fn open_existing(
        &self,
        owner_session_id: &SessionId,
        terminal_session_id: &SessionId,
    ) -> Result<DurableSession, OpenExistingError> {
        self.open_existing_scoped(owner_session_id, terminal_session_id, false)
            .await
    }

    /// [`Self::open_existing`], additionally carrying a
    /// [`CapabilityRoute::Proofs`] capability on the resumed session when
    /// `with_proofs` is set.
    ///
    /// [`Self::recover`] is the one caller whose resumed sessions may later need
    /// [`DurableSession::load_recovery_execution_scope`] to read a holder proof restricted
    /// `state` cannot reach, so it alone asks for `true` here; [`Self::open_terminal`] keeps
    /// asking for `false`, unchanged.
    ///
    /// A `with_proofs` capability that fails to open is swallowed to `None`
    /// rather than failing the whole resume, the same tolerance
    /// [`Self::recover`]'s own per-owner proofs capability already applies:
    /// most resumed sessions never reach the tmux guard that needs it, and
    /// one that does still gets the correctly-classified, non-definitive
    /// failure out of [`DurableSession::load_recovery_execution_scope`]
    /// itself rather than an unrelated one out of resuming.
    ///
    /// # Errors
    ///
    /// Same as [`Self::open_existing`].
    async fn open_existing_scoped(
        &self,
        owner_session_id: &SessionId,
        terminal_session_id: &SessionId,
        with_proofs: bool,
    ) -> Result<DurableSession, OpenExistingError> {
        let mut state = self.open_capability(owner_session_id, CapabilityRoute::State).await?;
        let record = load_record(&mut state, terminal_session_id).await?;
        if record.owner_session_id != *owner_session_id {
            return Err(OpenExistingError::InvalidTerminalRecord);
        }
        let proofs = if with_proofs {
            self.open_capability(owner_session_id, CapabilityRoute::Proofs)
                .await
                .ok()
        } else {
            None
        };
        Ok(DurableSession::resume(record, state, proofs, self.options))
    }

    /// Finds the one durable session on disk filed under
    /// `terminal_session_id`, opens it, and registers it as a resident,
    /// bare (no live `Session` wraps it), behind the same lock-guarded
    /// handle a live resident would be. Errors if a resident is already
    /// registered under that id instead of returning it, matching the
    /// reference.
    ///
    /// # Errors
    ///
    /// [`OpenTerminalError::TerminalSessionResident`] when a resident is
    /// already registered under `terminal_session_id`,
    /// [`OpenTerminalError::DuplicateTerminalSession`] when more than one
    /// owner's directory names a record for it, and
    /// [`OpenTerminalError::TerminalSessionNotFound`] when no owner's
    /// directory does.
    pub(crate) async fn open_terminal(
        &mut self,
        terminal_session_id: &SessionId,
    ) -> Result<Rc<Mutex<dyn ResidentDurable>>, OpenTerminalError> {
        if self.residents.contains_key(terminal_session_id) {
            return Err(OpenTerminalError::TerminalSessionResident);
        }
        let name = ManagedName::new(record_name(terminal_session_id))?;
        let mut found: Option<(SessionId, DurableSession)> = None;
        for leaf in self.sessions_dir.children().await.map_err(ChildStoreError::from)? {
            let Ok(owner_id) = SessionId::new(leaf.as_str()) else {
                continue;
            };
            let Ok(mut capability) = self.open_capability(&owner_id, CapabilityRoute::State).await else {
                continue;
            };
            match capability.stat(ManagedChildKind::TerminalState, &name).await {
                Ok(_) => {}
                Err(ChildStoreError::NotFound) => continue,
                Err(error) => return Err(error.into()),
            }
            if found.is_some() {
                return Err(OpenTerminalError::DuplicateTerminalSession);
            }
            let session = self.open_existing(&owner_id, terminal_session_id).await?;
            found = Some((owner_id, session));
        }
        let (_, session) = found.ok_or(OpenTerminalError::TerminalSessionNotFound)?;
        let handle: Rc<Mutex<dyn ResidentDurable>> = Rc::new(Mutex::new(session));
        self.register_resident(terminal_session_id.clone(), Rc::clone(&handle));
        Ok(handle)
    }

    /// Makes room for `additional` more bytes on behalf of `active_session_id`,
    /// evicting the oldest eligible candidate, one at a time, until there is
    /// enough.
    ///
    /// # Errors
    ///
    /// [`EnsureProfileCapacityError::CapacityExceeded`] when nothing left to
    /// evict still leaves the profile over budget, and whatever else scanning,
    /// retrying a pending cleanup, or a session's own eviction fails with.
    pub(crate) async fn ensure_profile_capacity(
        &mut self,
        additional: u64,
        active_session_id: &SessionId,
    ) -> Result<(), EnsureProfileCapacityError> {
        self.retry_pending_cleanups().await?;
        loop {
            let candidates = self.scan_payload_candidates().await?;
            let required = candidates
                .total_bytes
                .checked_add(additional)
                .ok_or(EnsureProfileCapacityError::CapacityExceeded)?;
            if required <= self.options.profile_limit {
                return Ok(());
            }
            let selection = choose_eviction(&candidates.items, active_session_id)
                .ok_or(EnsureProfileCapacityError::CapacityExceeded)?;
            let candidate = &candidates.items[selection.index];
            if let Some(resident) = self.resident_by_id(&candidate.session_id) {
                let mut guard = resident.lock().await;
                evict(guard.durable_mut(), selection.class).await?;
            } else {
                let mut session = self
                    .open_existing(&candidate.owner_session_id, &candidate.session_id)
                    .await?;
                evict(&mut session, selection.class).await?;
            }
        }
    }

    /// Retries every session's pending journal, checkpoint and event cleanup,
    /// one more time.
    ///
    /// # Errors
    ///
    /// Whatever listing the profile's own sessions directory, or any one
    /// session's own retried cleanup, fails with.
    pub(crate) async fn retry_pending_cleanups(&mut self) -> Result<(), RetryPendingCleanupsError> {
        for leaf in self.sessions_dir.children().await.map_err(ChildStoreError::from)? {
            let Ok(owner_id) = SessionId::new(leaf.as_str()) else {
                continue;
            };
            let Ok(mut capability) = self.open_capability(&owner_id, CapabilityRoute::State).await else {
                continue;
            };
            let Ok(names) = capability.iterate(ManagedChildKind::TerminalState).await else {
                continue;
            };
            for name in names {
                let Some(terminal_id) = terminal_id_from_record_name(name.as_str()) else {
                    continue;
                };
                match self.resident_by_id(&terminal_id) {
                    Some(resident) => {
                        let mut guard = resident.lock().await;
                        let session = guard.durable_mut();
                        session.retry_journal_cleanup().await?;
                        session.retry_checkpoint_cleanup().await?;
                        session.retry_event_cleanup().await?;
                    }
                    None => {
                        let Ok(mut session) = self.open_existing(&owner_id, &terminal_id).await else {
                            continue;
                        };
                        session.retry_journal_cleanup().await?;
                        session.retry_checkpoint_cleanup().await?;
                        session.retry_event_cleanup().await?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Every session's stored payload bytes, weighed as eviction candidates,
    /// and their combined size.
    ///
    /// # Errors
    ///
    /// Whatever listing the profile's own sessions directory fails with, and
    /// [`ScanPayloadCandidatesError::CapacityExceeded`] when the running total
    /// overflows a `u64`.
    pub(crate) async fn scan_payload_candidates(&self) -> Result<CandidateList, ScanPayloadCandidatesError> {
        let mut list = CandidateList::default();
        for leaf in self.sessions_dir.children().await.map_err(ChildStoreError::from)? {
            let Ok(owner_id) = SessionId::new(leaf.as_str()) else {
                continue;
            };
            let Ok(mut capability) = self.open_capability(&owner_id, CapabilityRoute::State).await else {
                continue;
            };
            let Ok(names) = capability.iterate(ManagedChildKind::TerminalState).await else {
                continue;
            };
            for name in &names {
                if !is_payload_artifact_name(name.as_str()) {
                    continue;
                }
                let Ok(stat) = capability.stat(ManagedChildKind::TerminalState, name).await else {
                    continue;
                };
                let header_bytes = CHECKPOINT_HEADER_BYTES as u64;
                let payload_bytes = if name.as_str().starts_with("checkpoint-") && stat.size >= header_bytes {
                    stat.size - header_bytes
                } else {
                    stat.size
                };
                list.total_bytes = list
                    .total_bytes
                    .checked_add(payload_bytes)
                    .ok_or(ScanPayloadCandidatesError::CapacityExceeded)?;
            }
            for name in &names {
                let Some(terminal_id) = terminal_id_from_record_name(name.as_str()) else {
                    continue;
                };
                let Ok(record) = load_record(&mut capability, &terminal_id).await else {
                    continue;
                };
                if is_live(record.lifecycle) {
                    let reserve = checkpoint_reserve_bytes(record.dimensions);
                    let covered_reserve = reserve.saturating_sub(record.checkpoint_payload_bytes);
                    list.total_bytes = list
                        .total_bytes
                        .checked_add(covered_reserve)
                        .ok_or(ScanPayloadCandidatesError::CapacityExceeded)?;
                }
                let covered_live_bytes = super::eviction::covered_live_bytes(&record)
                    .map_err(|_| ScanPayloadCandidatesError::CapacityExceeded)?;
                list.items.push(PayloadCandidate {
                    owner_session_id: record.owner_session_id.clone(),
                    session_id: record.session_id.clone(),
                    lifecycle: record.lifecycle,
                    created_at_ms: record.created_at_ms,
                    journal_bytes: record.journal_payload_bytes,
                    checkpoint_bytes: record.checkpoint_payload_bytes,
                    covered_live_bytes,
                });
            }
        }
        Ok(list)
    }

    /// Reconciles the sessions of every owner filed under this profile whose
    /// owning the runtime process instance is proven gone, isolating or repairing
    /// whatever it finds along the way.
    ///
    /// This startup pass stays profile-wide only because tmux adoption needs it: a session
    /// whose host is gone can be adopted by no one else. A failure on one terminal becomes a
    /// diagnostic for that terminal rather than refusing every other owner's sessions.
    ///
    /// # Errors
    ///
    /// Whatever listing the profile's own sessions directory fails with.
    pub(crate) async fn recover(
        &mut self,
        host_identity: &OwnerIdentity,
        now: UnixMillis,
        processes: &dyn BackgroundProcesses,
    ) -> Result<RecoveredList, RecoverError> {
        let reconciler = ReconcilingOwner::new(host_identity.clone());
        let mut recovered = RecoveredList::default();
        for leaf in self.sessions_dir.children().await.map_err(ChildStoreError::from)? {
            let Ok(owner_id) = SessionId::new(leaf.as_str()) else {
                continue;
            };
            let pass = OwnerPass {
                owner_id: &owner_id,
                reconciler: &reconciler,
                scope: ReconcileScope::Profile,
                held_elsewhere: &|_| false,
                now,
                processes,
            };
            if self.recover_owner(&pass, &mut recovered).await.is_err() {
                continue;
            }
        }
        Ok(recovered)
    }

    /// Reconciles the sessions of the one owner `claim` names, after
    /// authorizing it. A session owned by a running runtime process instance,
    /// including this one, or held open by `held_elsewhere`, is never
    /// modified. Other owners are never scanned.
    ///
    /// The caller must finish any pending close in the returned list.
    ///
    /// # Errors
    ///
    /// [`OwnerCatalogError::Claim`] when `claim` does not hold up, and
    /// [`OwnerCatalogError::Recover`] with the exact failure of the first
    /// session that could not be reconciled.
    pub(crate) async fn reconcile_owner(
        &self,
        claim: &OwnerCatalogAuthorityClaim,
        host_identity: &OwnerIdentity,
        held_elsewhere: &dyn Fn(&SessionId) -> bool,
        now: UnixMillis,
        processes: &dyn BackgroundProcesses,
    ) -> Result<RecoveredList, OwnerCatalogError> {
        self.verify_owner_catalog_claim(claim).await?;
        let reconciler = ReconcilingOwner::new(host_identity.clone());
        let pass = OwnerPass {
            owner_id: &claim.principal.durable_session_id,
            reconciler: &reconciler,
            scope: ReconcileScope::Owner,
            held_elsewhere,
            now,
            processes,
        };
        let mut recovered = RecoveredList::default();
        self.recover_owner(&pass, &mut recovered)
            .await
            .map_err(OwnerCatalogError::Recover)?;
        Ok(recovered)
    }

    /// Only terminal records are visited: artifacts without a record may be a start that
    /// another running process has not finished writing, so they are left alone.
    async fn recover_owner(&self, pass: &OwnerPass<'_>, recovered: &mut RecoveredList) -> Result<(), RecoverError> {
        let mut state = match self.open_capability(pass.owner_id, CapabilityRoute::State).await {
            Ok(state) => state,
            Err(ChildStoreError::NotFound) => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let names = match state.iterate(ManagedChildKind::TerminalState).await {
            Ok(names) => names,
            Err(ChildStoreError::NotFound) => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        drop(state);
        for name in &names {
            let Some(terminal_id) = super::naming::terminal_id_from_record_name(name.as_str()) else {
                continue;
            };
            if self.resident_by_id(&terminal_id).is_some() || (pass.held_elsewhere)(&terminal_id) {
                continue;
            }
            let mut session = match self.open_existing_scoped(pass.owner_id, &terminal_id, true).await {
                Ok(session) => session,
                Err(error) => {
                    recovered.append_diagnostic(pass.owner_id, &terminal_id, error.to_string());
                    continue;
                }
            };
            match pass.reconciler.liveness_of(session.record(), pass.processes) {
                OwnerLiveness::Running | OwnerLiveness::Unknown => continue,
                OwnerLiveness::Gone => {}
            }
            let record = session.record();
            if pass.scope == ReconcileScope::Owner
                && record.backend == Backend::Tmux
                && matches!(record.lifecycle, Lifecycle::Starting | Lifecycle::Running)
            {
                continue;
            }
            match self.recover_terminal(pass, &terminal_id, &mut session, recovered).await {
                Ok(()) => recovered.sessions.push(session),
                Err(error) if pass.scope == ReconcileScope::Profile => {
                    recovered.append_diagnostic(pass.owner_id, &terminal_id, error.to_string());
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Repairs one session whose owner is proven gone.
    ///
    /// A tmux session still starting or running is handed to tmux's own recovery rather than
    /// ended here.
    async fn recover_terminal(
        &self,
        pass: &OwnerPass<'_>,
        terminal_id: &SessionId,
        session: &mut DurableSession,
        recovered: &mut RecoveredList,
    ) -> Result<(), RecoverError> {
        let owner_id = pass.owner_id;
        let now = pass.now;
        let repaired_close = match session.reconcile_close_transaction(now).await {
            Ok(repaired) => repaired,
            Err(error) => match classify_close_recovery_error(close_recovery_fault(&error)) {
                CloseRecoveryErrorClass::Isolate => {
                    session.isolate_invalid_close_transaction(now).await?;
                    recovered.append_diagnostic(owner_id, terminal_id, "InvalidCloseTransaction");
                    false
                }
                CloseRecoveryErrorClass::Propagate => return Err(error.into()),
            },
        };
        if repaired_close {
            recovered.append_diagnostic(owner_id, terminal_id, "CloseTransactionReconciled");
        }

        let removed_orphans = match session.reconcile_unreferenced_artifacts().await {
            Ok(removed) => removed,
            Err(error) => {
                recovered.append_diagnostic(owner_id, terminal_id, error.to_string());
                false
            }
        };
        if removed_orphans {
            recovered.append_diagnostic(owner_id, terminal_id, "UnreferencedArtifacts");
        }

        let mut authority_recoverable = true;
        let repaired_authority = match session.reconcile_authority().await {
            Ok(repaired) => repaired,
            Err(error) => {
                if !is_definitive_recovery_authority_error(&error) {
                    return Err(error.into());
                }
                recovered.append_diagnostic(owner_id, terminal_id, error.to_string());
                authority_recoverable = false;
                false
            }
        };
        if repaired_authority {
            recovered.append_diagnostic(owner_id, terminal_id, "AuthorityRecordReconciled");
        }

        let repaired_journal = match session.reconcile_journals().await {
            Ok(repaired) => repaired,
            Err(error) => {
                recovered.append_diagnostic(owner_id, terminal_id, error.to_string());
                false
            }
        };
        if repaired_journal {
            recovered.append_diagnostic(owner_id, terminal_id, "CorruptJournalChain");
        }

        if let Err(error) = session.reconcile_checkpoint(now).await {
            recovered.append_diagnostic(owner_id, terminal_id, error.to_string());
        }

        let repaired_events = match session.reconcile_events().await {
            Ok(repaired) => repaired,
            Err(error) => {
                recovered.append_diagnostic(owner_id, terminal_id, error.to_string());
                false
            }
        };
        if repaired_events {
            recovered.append_diagnostic(owner_id, terminal_id, "CorruptEventChain");
        }

        let record = session.record();
        let lifecycle = record.lifecycle;
        if record.backend == Backend::Tmux && matches!(lifecycle, Lifecycle::Starting | Lifecycle::Running) {
            if authority_recoverable && let Err(error) = session.load_recovery_execution_scope().await {
                if !is_definitive_recovery_authority_error(&error) {
                    return Err(error.into());
                }
                recovered.append_diagnostic(owner_id, terminal_id, error.to_string());
                authority_recoverable = false;
            }
            if !authority_recoverable {
                session.persist_lost(now).await?;
            }
            return Ok(());
        }

        let facts = RecoveryFacts {
            record: RecordEvidence::Valid,
            lifecycle,
            termination_present: record.termination.is_some(),
            host: HostEvidence::Absent,
            process: process_evidence_for(record, pass.processes),
            checkpoint: checkpoint_evidence_for(record),
        };
        match recovery::reconcile(facts).disposition {
            Disposition::MarkLost => session.persist_lost(now).await?,
            Disposition::FinalizeExited => session.finalize_exited(now).await?,
            Disposition::RetainFinal => {}
            Disposition::RetainLive | Disposition::Unavailable | Disposition::IsolateCorrupt => {
                unreachable!("a valid record whose owner is gone is never kept live")
            }
        }
        session.release_completed_handles();
        Ok(())
    }

    /// Whether `claim` is entitled to act as the holder of the owner-catalog
    /// entry it names, reached through this store rather than a capability
    /// the caller already holds.
    ///
    /// # Errors
    ///
    /// [`VerifyOwnerCatalogClaimError`] when the claim's own durable session
    /// cannot be reached, when no owner-catalog entry is filed under its key,
    /// or when the entry that is filed does not agree with the claim.
    pub(crate) async fn verify_owner_catalog_claim(
        &self,
        claim: &OwnerCatalogAuthorityClaim,
    ) -> Result<(), VerifyOwnerCatalogClaimError> {
        let mut capability = self
            .open_capability(&claim.principal.durable_session_id, CapabilityRoute::State)
            .await?;
        let key = owner_catalog_key(&claim.principal, claim.actor);
        let name = catalog_authority_name(&key);
        let authority = load_owner_catalog_authority(&mut capability, &name).await?;
        verify_owner_catalog_authority(&authority, claim)?;
        Ok(())
    }

    /// Every terminal `claim`'s durable session owns, as the caller is
    /// entitled to see it.
    ///
    /// # Errors
    ///
    /// [`OwnerCatalogError::Claim`] when `claim` does not hold up, and
    /// [`OwnerCatalogError::Capability`] when its durable session's own
    /// capability cannot be opened or listed.
    pub(crate) async fn owner_catalog(
        &self,
        claim: &OwnerCatalogAuthorityClaim,
        processes: &dyn BackgroundProcesses,
        clock: &dyn Clock,
    ) -> Result<Vec<CatalogEntry>, OwnerCatalogError> {
        self.verify_owner_catalog_claim(claim).await?;
        let mut capability = self
            .open_capability(&claim.principal.durable_session_id, CapabilityRoute::State)
            .await?;
        let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
        let names = capability.iterate(ManagedChildKind::TerminalState).await?;
        let mut entries = Vec::new();
        for name in &names {
            let Some(terminal_id) = super::naming::terminal_id_from_record_name(name.as_str()) else {
                continue;
            };
            let Ok(mut record) = load_record(&mut capability, &terminal_id).await else {
                continue;
            };
            if record.owner_session_id != claim.principal.durable_session_id {
                continue;
            }
            let Ok(authority) = load_authority(&mut capability, &terminal_id).await else {
                continue;
            };
            if !owner_catalog_scope_matches(&claim.principal, authority.grant.principal()) {
                continue;
            }
            reconcile_takeover_owner_record(&mut capability, processes, &mut record, now).await?;
            entries.push(CatalogEntry {
                facts: facts_from_record(&record),
                cwd: record.cwd.clone(),
                workspace_root: authority.grant.principal().workspace_root.clone(),
                authorization: catalog_authorization(&record, &authority, claim.actor),
            });
        }
        Ok(entries)
    }
}

#[async_trait::async_trait(?Send)]
impl OwnerCatalogVerifier for ProfileStore {
    async fn verify_owner_catalog_claim(&self, claim: &OwnerCatalogAuthorityClaim) -> Result<(), StoreError> {
        match ProfileStore::verify_owner_catalog_claim(self, claim).await {
            Ok(()) => Ok(()),
            Err(VerifyOwnerCatalogClaimError::Capability(error)) => Err(StoreError::Store(error)),
            Err(VerifyOwnerCatalogClaimError::Authority(LoadOwnerCatalogAuthorityError::NotFound)) => {
                Err(StoreError::ActorRoleMismatch)
            }
            Err(VerifyOwnerCatalogClaimError::Authority(LoadOwnerCatalogAuthorityError::Invalid)) => {
                Err(StoreError::Authority(InvalidAuthorityRecordError))
            }
            Err(VerifyOwnerCatalogClaimError::Authority(LoadOwnerCatalogAuthorityError::Store(error))) => {
                Err(StoreError::Store(error))
            }
            Err(VerifyOwnerCatalogClaimError::Claim(InvalidOwnerCatalogClaimError::PrincipalMismatch)) => {
                Err(StoreError::PrincipalMismatch)
            }
            Err(VerifyOwnerCatalogClaimError::Claim(InvalidOwnerCatalogClaimError::InvalidHolderProof)) => {
                Err(StoreError::InvalidHolderProof)
            }
        }
    }
}

/// One durable session's terminal, as the owner catalog lists it for its
/// owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CatalogEntry {
    /// What the terminal is right now.
    pub facts: SessionFacts,
    /// Where it started.
    pub cwd: String,
    /// The workspace its session is working in.
    pub workspace_root: AuthorityText,
    /// What the caller asking for this entry may do with the terminal.
    pub authorization: Authorization,
}

/// Why [`ProfileStore::owner_catalog`] could not be listed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum OwnerCatalogError {
    /// The claim asking for the catalog does not hold up.
    #[error(transparent)]
    Claim(#[from] VerifyOwnerCatalogClaimError),
    /// The claim's own durable session could not be reached or listed.
    #[error(transparent)]
    Capability(#[from] ChildStoreError),
    /// A terminal record could not be reconciled against its owner's own
    /// take-over evidence.
    #[error(transparent)]
    Reconcile(#[from] SaveRecordError),
    /// A session whose owner is gone could not be reconciled.
    #[error(transparent)]
    Recover(RecoverError),
}

/// Why [`ProfileStore::verify_owner_catalog_claim`] could not confirm a
/// claim.
#[derive(Debug, thiserror::Error)]
pub(crate) enum VerifyOwnerCatalogClaimError {
    /// The claim's own durable session could not be reached.
    #[error(transparent)]
    Capability(#[from] ChildStoreError),
    /// No owner-catalog entry is filed under the claim's key.
    #[error(transparent)]
    Authority(#[from] LoadOwnerCatalogAuthorityError),
    /// What is filed does not agree with the claim.
    #[error(transparent)]
    Claim(#[from] InvalidOwnerCatalogClaimError),
}

/// The name an owner-catalog entry's authority is filed under, given its key.
pub(super) fn catalog_authority_name(key: &str) -> String {
    format!("catalog-authority-{key}.json")
}

/// The name an owner-catalog entry's proof is filed under, given its key.
fn catalog_proof_name(key: &str) -> String {
    format!("catalog-proof-{key}")
}

/// The name of the advisory lock guarding one owner-catalog entry, given its
/// key.
fn catalog_lock_name(key: &str) -> Result<ManagedName, ChildStoreError> {
    ManagedName::new(format!("catalog-{key}.lock"))
}

/// Facts a caller has already decided identify one durable session's
/// owner-catalog entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerCatalogAuthorityReload {
    /// The profile the session is running under.
    pub profile_user: AuthorityText,
    /// The session that opened the terminal.
    pub durable_session_id: SessionId,
    /// The workspace the session is working in.
    pub workspace_root: AbsolutePath,
    /// How the person is talking to trogonai.
    pub transport_role: TransportRole,
    /// Which side of the session is claiming the entry.
    pub actor: ActorRole,
}

/// Why [`load_or_create_owner_catalog_claim`] could not produce a claim.
#[derive(Debug, thiserror::Error)]
pub enum LoadOrCreateOwnerCatalogClaimError {
    /// Nothing that could stand as an owner-catalog proof came back.
    #[error("proof of an owner-catalog claim is bytes nobody else can guess")]
    NoProof,
    /// The lock guarding this entry could not be taken.
    #[error(transparent)]
    Lock(#[from] ChildStoreError),
    /// What is filed under this entry's key does not parse or does not carry
    /// the current schema version.
    #[error(transparent)]
    Authority(#[from] LoadOwnerCatalogAuthorityError),
    /// The proof filed beside a parsed authority could not be read back.
    #[error(transparent)]
    Proof(#[from] ReadProofError),
    /// What is filed does not agree with the claim it was read back for.
    #[error(transparent)]
    Claim(#[from] InvalidOwnerCatalogClaimError),
}

/// Reads back the caller's own owner-catalog entry, minting and filing one if
/// none is there yet.
///
/// # Errors
///
/// See [`LoadOrCreateOwnerCatalogClaimError`].
pub async fn load_or_create_owner_catalog_claim(
    owner: &mut SessionChildCapability,
    input: OwnerCatalogAuthorityReload,
    entropy: &dyn Entropy,
    clock: &dyn Clock,
    timer: &dyn Timer,
    cancel: &CancelToken,
) -> Result<OwnerCatalogAuthorityClaim, LoadOrCreateOwnerCatalogClaimError> {
    let principal = OwnerCatalogPrincipal {
        profile_user: input.profile_user,
        durable_session_id: input.durable_session_id,
        workspace_root: input.workspace_root,
        transport_role: input.transport_role,
    };
    let key = owner_catalog_key(&principal, input.actor);
    let authority_name = catalog_authority_name(&key);
    let proof_name = catalog_proof_name(&key);
    let lock_name = catalog_lock_name(&key)?;

    let _lock = owner
        .acquire_timed_advisory_lock(
            ManagedChildKind::TerminalState,
            &lock_name,
            OWNER_CATALOG_LOCK_TIMEOUT,
            clock,
            timer,
            cancel,
        )
        .await?;

    match load_owner_catalog_authority(owner, &authority_name).await {
        Ok(authority) => {
            let proof = read_owner_catalog_proof(owner, &proof_name).await?;
            let claim = OwnerCatalogAuthorityClaim {
                principal,
                actor: input.actor,
                proof,
            };
            verify_owner_catalog_authority(&authority, &claim)?;
            return Ok(claim);
        }
        Err(LoadOwnerCatalogAuthorityError::NotFound) => {}
        Err(other) => return Err(other.into()),
    }

    let proof = mint_owner_catalog_proof(entropy).ok_or(LoadOrCreateOwnerCatalogClaimError::NoProof)?;
    let claim = OwnerCatalogAuthorityClaim {
        principal,
        actor: input.actor,
        proof,
    };
    write_owner_catalog_proof(owner, &proof_name, &proof).await?;
    write_owner_catalog_authority(owner, &authority_name, &claim).await?;
    Ok(claim)
}

/// Asks `entropy` for bytes that stand as an owner-catalog proof, giving up
/// after [`OWNER_CATALOG_PROOF_ATTEMPTS`] tries.
fn mint_owner_catalog_proof(entropy: &dyn Entropy) -> Option<OwnerCatalogProof> {
    let mut bytes = [0u8; 32];
    (0..OWNER_CATALOG_PROOF_ATTEMPTS).find_map(|_| {
        entropy.fill(&mut bytes);
        OwnerCatalogProof::new(bytes).ok()
    })
}

/// Facts a caller has already decided identify one terminal's claimed
/// authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AuthorityReload {
    /// The terminal the claim is for.
    pub terminal_session_id: SessionId,
    /// Whose the session is.
    pub principal: Principal,
    /// Which side of the session is claiming it.
    pub actor: ActorRole,
    /// Which hand-over the claim is presented under.
    pub generation: AuthorityGeneration,
}

/// Facts a caller has already decided identify a terminal's owner, without
/// trusting the terminal's own working directory, backend or generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerAuthorityReload {
    /// The terminal the claim is for.
    pub terminal_session_id: SessionId,
    /// The profile the session is running under.
    pub profile_user: AuthorityText,
    /// The session that opened the terminal.
    pub durable_session_id: SessionId,
    /// The workspace the session is working in.
    pub workspace_root: AuthorityText,
    /// How the person is talking to trogonai.
    pub transport_role: TransportRole,
    /// Which side of the session is claiming it.
    pub actor: ActorRole,
}

/// Why a claimed or reloaded authority could not be held.
#[derive(Debug, thiserror::Error)]
pub enum ReloadAuthorityError {
    /// The claim is not for the principal, or the hand-over, that is on
    /// file.
    #[error("that claim is not for the principal or hand-over on file")]
    PrincipalMismatch,
    /// The authority on file has been taken back.
    #[error("that authority has been taken back")]
    AuthorityRevoked,
    /// The claim's hand-over is not the one presently in force.
    #[error("that claim's hand-over is not the one presently in force")]
    StaleAuthorityGeneration,
    /// The claim is not this authority's actor.
    #[error("that claim is not this authority's actor")]
    ActorRoleMismatch,
    /// The claim does not hold the right proof.
    #[error("that claim does not hold the right proof")]
    InvalidHolderProof,
    /// The record naming the terminal could not be read back.
    #[error(transparent)]
    Record(#[from] LoadRecordError),
    /// The authority on file could not be read back.
    #[error(transparent)]
    Authority(#[from] LoadAuthorityError),
    /// The record and the authority on file disagree about the
    /// direct-human-model-read-only policy.
    #[error(transparent)]
    Observer(#[from] InvalidAuthorityRecordError),
    /// The holder proof filed for this terminal could not be read back.
    #[error(transparent)]
    Proof(#[from] ReadProofError),
    /// The claim would allow nothing, which is not a claim worth holding.
    #[error(transparent)]
    Held(#[from] InvalidAuthorityGrantError),
    /// An owner-catalog claim behind a human takeover could not be reached
    /// or minted.
    #[error(transparent)]
    OwnerCatalog(#[from] LoadOrCreateOwnerCatalogClaimError),
    /// The workspace this authority names is not one an owner-catalog entry
    /// can be filed under.
    #[error(transparent)]
    WorkspaceRoot(#[from] NotAbsolutePathError),
}

/// Reloads a claim through the managed-child capability of the durable runtime
/// session that owns the terminal it is for.
///
/// A terminal id alone cannot select where its proof is filed; `owner` is the capability
/// already open on the session that owns it.
///
/// # Errors
///
/// See [`ReloadAuthorityError`].
pub(crate) async fn reload_authority_claim(
    owner: &mut SessionChildCapability,
    input: AuthorityReload,
) -> Result<HeldClaim, ReloadAuthorityError> {
    let record = load_record(owner, &input.terminal_session_id).await?;
    if record.owner_session_id != input.principal.durable_session_id
        || record.cwd != input.principal.cwd.as_str()
        || record.backend != input.principal.backend
    {
        return Err(ReloadAuthorityError::PrincipalMismatch);
    }
    let authority = load_authority(owner, &input.terminal_session_id).await?;
    if record.authority_revoked || authority.revoked {
        return Err(ReloadAuthorityError::AuthorityRevoked);
    }
    let grant = &authority.grant;
    if *grant.principal() != input.principal {
        return Err(ReloadAuthorityError::PrincipalMismatch);
    }
    if record.authority_generation != input.generation || grant.generation() != input.generation {
        return Err(ReloadAuthorityError::StaleAuthorityGeneration);
    }
    if grant.actor() != input.actor {
        return Err(ReloadAuthorityError::ActorRoleMismatch);
    }
    let controls = grant.controls();

    let proof = read_proof(owner, &input.terminal_session_id).await?;
    let actual = proof_verifier(&proof, grant);
    if actual != authority.verifier {
        return Err(ReloadAuthorityError::InvalidHolderProof);
    }
    let claim = AuthorityClaim {
        principal: input.principal,
        actor: input.actor,
        generation: input.generation,
        proof,
        process_owner: None,
    };
    Ok(HeldClaim::new(claim, controls)?)
}

/// Reloads authority for the current runtime owner without trusting the caller's
/// own cwd, backend or generation: those facts are recovered from durable
/// state, and the active profile, session, workspace, transport and sandbox
/// identity must still match exactly.
///
/// # Errors
///
/// See [`ReloadAuthorityError`].
pub async fn reload_owner_authority_claim(
    owner: &mut SessionChildCapability,
    input: OwnerAuthorityReload,
) -> Result<HeldClaim, ReloadAuthorityError> {
    let record = load_record(owner, &input.terminal_session_id).await?;
    if record.owner_session_id != input.durable_session_id {
        return Err(ReloadAuthorityError::PrincipalMismatch);
    }
    let authority = load_authority(owner, &input.terminal_session_id).await?;
    let principal = authority.grant.principal().clone();
    if !owner_authority_principal_matches(&principal, &input, &record) {
        return Err(ReloadAuthorityError::PrincipalMismatch);
    }
    reload_authority_claim(
        owner,
        AuthorityReload {
            terminal_session_id: input.terminal_session_id,
            principal,
            actor: input.actor,
            generation: record.authority_generation,
        },
    )
    .await
}

/// Mints the session-shaped claim used only for an interactive human
/// takeover. The proof remains an owner-catalog proof; the host recognizes
/// and verifies that proof separately from the terminal's agent grant.
///
/// # Errors
///
/// See [`ReloadAuthorityError`], plus [`ReloadAuthorityError::ActorRoleMismatch`]
/// when `input.actor` is not [`ActorRole::Human`].
#[expect(clippy::expect_used, reason = "an owner-catalog proof is never all zeroes")]
pub(crate) async fn reload_human_takeover_authority_claim(
    owner: &mut SessionChildCapability,
    input: OwnerAuthorityReload,
    entropy: &dyn Entropy,
    clock: &dyn Clock,
    timer: &dyn Timer,
    cancel: &CancelToken,
) -> Result<HeldClaim, ReloadAuthorityError> {
    if input.actor != ActorRole::Human {
        return Err(ReloadAuthorityError::ActorRoleMismatch);
    }
    let record = load_record(owner, &input.terminal_session_id).await?;
    if record.owner_session_id != input.durable_session_id {
        return Err(ReloadAuthorityError::PrincipalMismatch);
    }
    let authority = load_authority(owner, &input.terminal_session_id).await?;
    let principal = authority.grant.principal().clone();
    if !owner_authority_principal_matches(&principal, &input, &record) || authority.revoked || record.authority_revoked
    {
        return Err(ReloadAuthorityError::PrincipalMismatch);
    }

    if authority.grant.actor() == ActorRole::Human {
        return reload_authority_claim(
            owner,
            AuthorityReload {
                terminal_session_id: input.terminal_session_id,
                principal,
                actor: ActorRole::Human,
                generation: record.authority_generation,
            },
        )
        .await;
    }

    let workspace_root = AbsolutePath::new(input.workspace_root.as_str().to_owned())?;
    let catalog = load_or_create_owner_catalog_claim(
        owner,
        OwnerCatalogAuthorityReload {
            profile_user: input.profile_user,
            durable_session_id: input.durable_session_id,
            workspace_root,
            transport_role: input.transport_role,
            actor: ActorRole::Human,
        },
        entropy,
        clock,
        timer,
        cancel,
    )
    .await?;

    let claim = AuthorityClaim {
        principal,
        actor: ActorRole::Human,
        generation: record.authority_generation,
        proof: crate::authority::HolderProof::new(*catalog.proof.bytes())
            .expect("an owner-catalog proof is never all zeroes"),
        process_owner: None,
    };
    Ok(HeldClaim::new(claim, AllowedControls::human_takeover())?)
}

/// Whether a stored authority's principal is the one `input` and `record`
/// together identify.
///
/// Shared by [`reload_owner_authority_claim`] and
/// [`reload_human_takeover_authority_claim`], which both recover a
/// principal from durable state and then check it agrees with the caller's
/// own claimed identity and the terminal's own record.
fn owner_authority_principal_matches(
    principal: &Principal,
    input: &OwnerAuthorityReload,
    record: &super::Record,
) -> bool {
    principal.profile_user == input.profile_user
        && principal.durable_session_id == input.durable_session_id
        && principal.workspace_root == input.workspace_root
        && principal.transport_role == input.transport_role
        && principal.cwd.as_str() == record.cwd
        && principal.backend == record.backend
        && principal.lifetime == TerminalLifetime::Session
}

async fn move_legacy_terminal(
    legacy: &mut SessionChildCapability,
    owner: &mut SessionChildCapability,
    terminal_id: &SessionId,
    options: &Options,
) -> Result<(), ChildStoreError> {
    let limit = usize::try_from(options.per_session_limit)
        .unwrap_or(usize::MAX)
        .saturating_add(LEGACY_FILE_SLACK_BYTES);
    let record = ManagedName::new(record_name(terminal_id))?;
    let mut moved = Vec::new();
    for kind in [ManagedChildKind::TerminalProofs, ManagedChildKind::TerminalState] {
        for name in legacy.iterate(kind).await? {
            if kind == ManagedChildKind::TerminalState && name == record {
                continue;
            }
            copy_if_absent(legacy, owner, kind, &name, limit).await?;
            moved.push((kind, name));
        }
    }
    copy_if_absent(legacy, owner, ManagedChildKind::TerminalState, &record, limit).await?;
    moved.push((ManagedChildKind::TerminalState, record));
    for (kind, name) in &moved {
        legacy.delete(*kind, name).await?;
    }
    Ok(())
}

async fn copy_if_absent(
    from: &mut SessionChildCapability,
    to: &mut SessionChildCapability,
    kind: ManagedChildKind,
    name: &ManagedName,
    limit: usize,
) -> Result<(), ChildStoreError> {
    if to.stat(kind, name).await.is_ok() {
        return Ok(());
    }
    let bytes = from.open_file_read_only(kind, name).await?.read_to_end(limit).await?;
    to.atomic_replace(kind, name, &bytes).await?;
    Ok(())
}

/// Deletes whatever a durable session's own start left behind in `state`,
/// and in `proofs`, after that start could not be completed.
async fn cleanup_partial_start(
    state: &mut SessionChildCapability,
    proofs: &mut SessionChildCapability,
    session_id: &SessionId,
) {
    cleanup_session_artifacts(state, Some(proofs), session_id).await;
}

#[cfg(test)]
mod tests;
