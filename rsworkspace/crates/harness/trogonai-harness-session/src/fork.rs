//! Starting a new session from the middle of an existing one.
//!
//! A fork is a copy of a session that stops at the start of a chosen prompt.
//! The session it was cut from is only read, so a run that still holds it
//! keeps writing undisturbed, and the fork is an ordinary session that can be
//! resumed like any other.

use crate::constants::FORK_MARK;
use std::fmt;
use std::num::NonZeroU64;
use std::sync::Arc;

use trogonai_harness_host::private_state::PrivateStore;

use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::id::SessionId;

use crate::child_store::{Mode, SessionChildCapability};
use crate::conversation_storage::read_existing_title;
use crate::durable_state::{DurableHistory, DurableSessionState};
use crate::layout::{self, generate_session_id};
use crate::log::{Options, SessionOpenError};
use crate::recover_copy::{
    RecoverySupport, SessionRecoveryError, copy_recovered_image_snapshots, copy_recovered_managed_children,
    image_snapshot_storage_dir, rebase_recovered_image_snapshots, recovery_initial_state,
};
use crate::recovery_staging::{RecoveryPromotionStatus, RecoveryStaging};
use crate::start::attach_loaded_writable_child_capability;
use crate::store::{ReadError, SessionStore, resolve_snapshot_locators};
use crate::store_types::ResumeOptions;
use crate::writable::SessionHost;

/// Which prompt of a session a fork starts at, counting from the first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ForkTurn(NonZeroU64);

impl ForkTurn {
    /// The prompt at `position`, where the first prompt is 1.
    #[must_use]
    pub fn new(position: u64) -> Option<Self> {
        NonZeroU64::new(position).map(Self)
    }

    /// The position of the prompt, where the first prompt is 1.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

impl fmt::Display for ForkTurn {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

/// A prompt a session can be forked at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForkPoint {
    turn: ForkTurn,
    prompt: String,
    history_index: usize,
}

impl ForkPoint {
    /// A place to fork shown for `prompt`, such as in a menu.
    ///
    /// Forking resolves the prompt again against the stored session, so a point
    /// made here names a prompt but is not proof that the session has it.
    #[must_use]
    pub fn new(turn: ForkTurn, prompt: impl Into<String>) -> Self {
        Self {
            turn,
            prompt: prompt.into(),
            history_index: usize::try_from(turn.get() - 1).unwrap_or(usize::MAX),
        }
    }

    /// Which prompt this is.
    #[must_use]
    pub const fn turn(&self) -> ForkTurn {
        self.turn
    }

    /// What the person typed.
    #[must_use]
    pub fn prompt(&self) -> &str {
        &self.prompt
    }
}

/// A session and the fork that was cut from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFork {
    /// The session that was forked, untouched.
    pub source_session_id: SessionId,
    /// The new session, holding every turn before the chosen prompt.
    pub forked_session_id: SessionId,
    /// How many turns came across.
    pub history_len: usize,
}

/// Why a fork could not be made.
#[derive(Debug, thiserror::Error)]
pub enum SessionForkError {
    /// The session has no such prompt.
    #[error("the session has no prompt {0}")]
    NoSuchPrompt(ForkTurn),
    /// The session would not read.
    #[error(transparent)]
    Read(#[from] ReadError),
    /// The copy could not be made, or could not be confirmed whole.
    #[error(transparent)]
    Copy(#[from] SessionRecoveryError),
}

impl From<SessionOpenError> for SessionForkError {
    fn from(error: SessionOpenError) -> Self {
        Self::Copy(error.into())
    }
}

impl SessionStore {
    /// The prompts of a session, oldest first, each a place a fork may start.
    ///
    /// # Errors
    ///
    /// See [`SessionForkError`].
    pub async fn fork_points(
        &self,
        session_id: &SessionId,
        host: &SessionHost<'_>,
    ) -> Result<Vec<ForkPoint>, SessionForkError> {
        let state = self.load_read_only(session_id, &ResumeOptions::default(), host).await?;
        Ok(scan_fork_points(&state.history))
    }

    /// Writes a new session holding the turns before `turn`.
    ///
    /// The session being forked is opened for reading only and is left exactly
    /// as it was, so it may be the session the caller is still writing to.
    ///
    /// # Errors
    ///
    /// See [`SessionForkError`].
    pub async fn fork_session_before_turn(
        &self,
        session_id: &SessionId,
        turn: ForkTurn,
        options: &Options,
        support: &RecoverySupport<'_>,
        host: &SessionHost<'_>,
    ) -> Result<SessionFork, SessionForkError> {
        let source_dir = self.open_session_dir(session_id).await?;
        if crate::conversation_storage::read_conversation_metadata(&PrivateStore::new(Arc::clone(&source_dir)))
            .await
            .map_err(|_| SessionRecoveryError::BoundaryInvalid)?
            .is_some_and(|metadata| metadata.schema_version >= crate::logical_read::METADATA_SCHEMA)
        {
            return Err(SessionRecoveryError::BoundaryInvalid.into());
        }
        let detail = self
            .load_read_only_detail(session_id, &ResumeOptions::default(), host)
            .await?;
        let stored_title = read_existing_title(&PrivateStore::new(Arc::clone(&source_dir)))
            .await
            .ok()
            .and_then(|(title, _)| title)
            .filter(|title| !title.trim().is_empty());
        let title = stored_title.or(detail.summary.title).map(|source| fork_title(&source));
        let mut recovered = detail.state;
        let point = scan_fork_points(&recovered.history)
            .into_iter()
            .find(|point| point.turn == turn)
            .ok_or(SessionForkError::NoSuchPrompt(turn))?;
        let context_start = recovered.history.context_start().min(point.history_index);
        let mut turns = recovered.history.into_turns();
        turns.truncate(point.history_index);
        // A client names its prompts within one session, and the fork is another.
        for user in turns.iter_mut().filter_map(HistoryTurn::user_mut) {
            user.operations.clear();
        }
        recovered.history =
            DurableHistory::restored(turns, context_start).unwrap_or_else(|| DurableHistory::new(Vec::new()));
        recovered.recovery_checkpoint = None;
        resolve_snapshot_locators(recovered.history.turns_mut(), self.root().display_root(), session_id)
            .map_err(SessionRecoveryError::from)?;
        let mut source_children = SessionChildCapability::init(
            source_dir,
            layout::session_dir(self.root().display_root(), session_id)
                .to_string_lossy()
                .into_owned(),
            Mode::ReadOnly,
        )
        .await
        .map_err(SessionRecoveryError::from)?;
        let history_len = recovered.history.turns().len();
        let forked_session_id = generate_session_id(host.clock.as_ref(), host.entropy);
        recovered.id = forked_session_id.clone();

        let staging_lock = self
            .acquire_recovery_staging_lock(options.session_lock_deadline, host)
            .await
            .map_err(SessionRecoveryError::from)?;
        let staging = RecoveryStaging::open(self).await.map_err(SessionRecoveryError::from)?;
        let outcome = async {
            staging
                .clean_abandoned(host.tracer)
                .await
                .map_err(SessionRecoveryError::from)?;
            self.stage_fork(
                &staging,
                ForkSource {
                    children: &mut source_children,
                    title: title.as_deref(),
                },
                recovered,
                options,
                support,
                host,
            )
            .await?;
            match staging.promote(self, &forked_session_id).await {
                Ok(RecoveryPromotionStatus::Promoted) => Ok(()),
                _ => Err(SessionRecoveryError::Indeterminate),
            }
        }
        .await;
        staging.close(host.tracer).await;
        staging_lock.release();
        outcome?;
        Ok(SessionFork {
            source_session_id: session_id.clone(),
            forked_session_id,
            history_len,
        })
    }

    async fn stage_fork(
        &self,
        staging: &RecoveryStaging,
        source: ForkSource<'_>,
        mut recovered: DurableSessionState,
        options: &Options,
        support: &RecoverySupport<'_>,
        host: &SessionHost<'_>,
    ) -> Result<(), SessionRecoveryError> {
        let staged_images = image_snapshot_storage_dir(staging.root().display_root(), &recovered.id);
        let final_images = image_snapshot_storage_dir(self.root().display_root(), &recovered.id);

        let mut staged = staging
            .root()
            .start_conversation_session(recovery_initial_state(&recovered), options, host)
            .await
            .map_err(|_| SessionRecoveryError::Indeterminate)?;
        attach_loaded_writable_child_capability(staging.root().display_root(), &mut staged).await?;
        copy_recovered_image_snapshots(&mut recovered.history, &staged_images, support.snapshots)?;
        rebase_recovered_image_snapshots(&mut recovered.history, &staged_images, &final_images)?;
        copy_recovered_managed_children(
            &recovered.history,
            source.children,
            staged.child_capability()?,
            support.replay,
        )
        .await?;
        let committed_at = recovered.updated_at.as_millis();
        staged
            .commit_durable_state_replacement(recovered, committed_at)
            .await
            .map_err(|_| SessionRecoveryError::Indeterminate)?;
        if let Some(title) = source.title {
            staged
                .rename_conversation(title)
                .await
                .map_err(|_| SessionRecoveryError::Indeterminate)?;
        }
        Ok(())
    }
}

struct ForkSource<'a> {
    children: &'a mut SessionChildCapability,
    title: Option<&'a str>,
}

fn fork_title(source: &str) -> String {
    if source.ends_with(FORK_MARK) {
        source.to_owned()
    } else {
        format!("{source}{FORK_MARK}")
    }
}

fn scan_fork_points(history: &DurableHistory) -> Vec<ForkPoint> {
    history
        .turns()
        .iter()
        .enumerate()
        .filter_map(|(history_index, turn)| Some((history_index, &turn.user()?.text)))
        .zip(1u64..)
        .filter_map(|((history_index, prompt), position)| {
            Some(ForkPoint {
                turn: ForkTurn::new(position)?,
                prompt: prompt.clone(),
                history_index,
            })
        })
        .collect()
}
