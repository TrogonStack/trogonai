//! Keeping the managed registry's picture of a TTY run up to date.

use std::num::NonZeroU64;
use std::sync::Arc;

use trogonai_harness_host::{CancelToken, Clock, Entropy, Timer, Tracer};
use trogonai_harness_session::child_store::SessionChildCapability;
use trogonai_harness_tooling::command_contract::CommandStatus;
use trogonai_harness_tooling::command_replay::ReplaySpoolStore;
use trogonai_harness_tooling::managed_execution::{
    ManagedExecutionError, Runtime as ManagedRuntime, SnapshotState, TtyCursor, TtyUpdate,
};
use trogonai_harness_types::{IdError, SessionId};

use crate::action_executor;
use crate::attention::ActorRole;
use crate::authority::{AuthorityClaim, OwnerCatalogAuthorityClaim, TransportRole};
use crate::cursor::{RawCursor, RawRange};
use crate::lifecycle::Lifecycle;
use crate::operation::HeldClaim;
use crate::render::{CellKind, RenderCell, RenderSnapshot};
use crate::request::{ActionRequest, InspectRequest, ListFilters, ReadRequest, ScreenRequest, WaitRequest};
use crate::result::{ActionOutcome, ActionResult, ReturnOutcome, SessionFacts, StructuredErrorCode};
use crate::shell::{Backend, ReturnCondition};
use crate::store::durable_session::DurableSession;
use crate::store::options::Options;
use crate::store::profile_store::{
    LoadOrCreateOwnerCatalogClaimError, OwnerAuthorityReload, OwnerCatalogAuthorityReload, ReloadAuthorityError,
    load_or_create_owner_catalog_claim, reload_owner_authority_claim,
};
use crate::store::record_store::load_record;
use crate::text::{AbsolutePath, AuthorityText};

use crate::constants::{ENDED_OWNER_READ_BYTES, ESCAPE, IMMEDIATE_WAIT_CEILING_MS, TIMEOUT_EXPIRED};

/// Why an observation could not be made.
#[derive(Debug, thiserror::Error)]
pub enum ObserveError {
    /// The host does not have that session.
    #[error("the terminal host does not have that session")]
    TerminalSessionNotFound,
    /// The host had that session and lost it.
    #[error("the terminal host lost that session")]
    TerminalSessionLost,
    /// The authority the observation was made under is no longer in force.
    #[error("the authority that observation was made under is no longer in force")]
    TerminalAuthorityLost,
    /// The observation was called off.
    #[error("the observation was called off")]
    Cancelled,
    /// The host refused for a reason that says nothing about the session.
    #[error("the terminal host would not say what that session is")]
    TerminalObservationFailed,
    /// The host answered one action with another action's result.
    #[error("the terminal host answered with another action's result")]
    InvalidTerminalResult,
    /// The registry does not have that run.
    #[error("the managed registry does not have that execution")]
    ExecutionNotFound,
    /// A read brought back output without moving the cursor past what it read.
    #[error("a read of a session's output left the cursor where it was")]
    TerminalReadDidNotAdvance,
    /// A managed identity is not one a terminal session could be named by.
    #[error("a managed execution is not named the way a terminal session is")]
    ExecutionId(#[from] IdError),
    /// A cursor the registry kept does not name a segment.
    #[error("a managed execution's cursor does not name a segment of its output")]
    InvalidTtyCursor,
    /// The authority for one session could not be read back.
    #[error(transparent)]
    Authority(#[from] ReloadAuthorityError),
    /// The owner-catalog authority could not be read back or minted.
    #[error(transparent)]
    OwnerCatalog(#[from] LoadOrCreateOwnerCatalogClaimError),
    /// The registry would not take the observation.
    #[error(transparent)]
    Managed(#[from] ManagedExecutionError),
    /// The session is not running yet.
    #[error("the terminal session is not ready to inspect")]
    TerminalNotReady,
    /// The session has no command to show.
    #[error("the terminal session has no launch command")]
    TerminalCommandUnavailable,
}

impl ObserveError {
    /// The stable failure name exposed to callers.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::TerminalSessionNotFound => "TerminalSessionNotFound",
            Self::TerminalSessionLost => "TerminalSessionLost",
            Self::TerminalAuthorityLost => "TerminalAuthorityLost",
            Self::Cancelled => "Cancelled",
            Self::TerminalObservationFailed => "TerminalObservationFailed",
            Self::InvalidTerminalResult => "InvalidTerminalResult",
            Self::ExecutionNotFound => "ExecutionNotFound",
            Self::TerminalReadDidNotAdvance => "TerminalReadDidNotAdvance",
            Self::ExecutionId(_) => "InvalidExecutionId",
            Self::InvalidTtyCursor => "InvalidTtyCursor",
            Self::Authority(_) | Self::OwnerCatalog(_) => "TerminalAuthorityLost",
            Self::Managed(_) => "ManagedExecutionFailed",
            Self::TerminalNotReady => "TerminalNotReady",
            Self::TerminalCommandUnavailable => "TerminalCommandUnavailable",
        }
    }

    /// Whether this says the session is not coming back.
    ///
    /// A session that is gone is marked lost in the registry rather than left looking live;
    /// anything else is a failure of this one attempt to look at it.
    #[must_use]
    pub const fn is_definitive_loss(&self) -> bool {
        matches!(
            self,
            Self::TerminalSessionNotFound | Self::TerminalSessionLost | Self::TerminalAuthorityLost
        )
    }
}

/// A read-only view of a running session's metadata and screen.
///
/// The caller owns the copied bytes; reading this view does not acknowledge output or acquire a
/// terminal write lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputReview {
    /// Which session was inspected.
    pub session_id: SessionId,
    /// What it was started with.
    pub launch_command: String,
    /// Where it is running.
    pub cwd: String,
    /// What it is showing, as text.
    pub screen: String,
}

/// One observation of a TTY session, as the registry takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    /// What the session turned out to be.
    pub state: SnapshotState,
    /// What to show for it, which is the screen when the bytes repaint one.
    pub output: Vec<u8>,
    /// The bytes exactly as the session wrote them.
    pub replay_output: Vec<u8>,
    /// Where a later observation picks up.
    pub next_cursor: TtyCursor,
    /// Whether output was dropped before it could be read.
    pub output_incomplete: bool,
    /// Whether the session's wait window ran out.
    pub timed_out: bool,
    /// Whether the bytes read repaint the screen.
    pub repainted: bool,
}

/// When an observation shows the screen instead of the bytes it read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenRead {
    /// Show the screen when the bytes read repaint it.
    WhenRepainted,
    /// Show the screen even when the bytes read do not repaint it, as at the end of a wait whose
    /// earlier reads did.
    Always,
    /// Never show the screen, as for a read partway through a wait, whose screen is not shown.
    Never,
}

/// What it takes to observe the TTY sessions one session owns.
pub struct Observer<'obs, 'host> {
    /// The client the terminal host answers on.
    pub terminal_client: &'obs mut crate::client::Runtime<'host>,
    /// The registry whose TTY entries are being kept current.
    pub managed_runtime: &'obs ManagedRuntime,
    /// The private state the session's terminal authority is filed in.
    pub owner: &'obs mut SessionChildCapability,
    /// Where a newly registered run's replay bytes are spooled.
    pub replay_capability: Arc<dyn ReplaySpoolStore>,
    /// The profile the session is running under.
    pub profile_user: AuthorityText,
    /// The session that opened the terminals.
    pub durable_session_id: SessionId,
    /// The workspace the session is working in.
    pub workspace_root: AbsolutePath,
    /// How the person is talking to trogonai.
    pub transport_role: TransportRole,
    /// Most output the registry retains for direct delivery.
    pub max_output_bytes: usize,
    /// Where the proof of a newly minted owner-catalog claim comes from.
    pub entropy: &'obs dyn Entropy,
    /// What the store reads the time from.
    pub clock: &'obs dyn Clock,
    /// What the store waits on.
    pub timer: &'obs dyn Timer,
    /// Whether the work has been called off.
    pub cancel: &'obs CancelToken,
    /// Where a refresh that had to be skipped is recorded.
    pub tracer: &'obs Tracer,
}

impl Observer<'_, '_> {
    /// Copies a running session's metadata and screen for input review.
    ///
    /// Reading the returned view does not acknowledge output or acquire a write lease.
    ///
    /// # Errors
    ///
    /// See [`ObserveError`].
    pub async fn inspect_input(&mut self, session_id: &SessionId) -> Result<InputReview, ObserveError> {
        let held = self.reload_authority(session_id).await?;
        let authority = held.claim().clone();
        let inspected = self
            .execute(ActionRequest::Inspect(InspectRequest {
                session_id: session_id.clone(),
                authority: Some(authority.clone()),
            }))
            .await;
        let value = match inspected {
            ActionOutcome::Failure(failure) => return Err(map_terminal_failure(failure.code)),
            ActionOutcome::Success(ActionResult::Inspect(value)) => *value,
            ActionOutcome::Success(_) => return Err(ObserveError::InvalidTerminalResult),
        };
        if value.session.session_id != *session_id || value.session.lifecycle != Lifecycle::Running {
            return Err(ObserveError::TerminalNotReady);
        }
        let Some(command) = value.command else {
            return Err(ObserveError::TerminalCommandUnavailable);
        };
        Ok(InputReview {
            session_id: session_id.clone(),
            launch_command: command.as_str().to_owned(),
            cwd: value.cwd.as_str().to_owned(),
            screen: self.current_screen_text(session_id, &authority).await?,
        })
    }

    /// Brings one TTY entry up to date.
    ///
    /// The identity the registry keeps is a string and the identity a terminal action is taken
    /// against is a [`SessionId`], so one that could not name a session is refused here rather
    /// than further in.
    ///
    /// # Errors
    ///
    /// See [`ObserveError`].
    pub async fn refresh(&mut self, execution_id: &str, command: &str) -> Result<(), ObserveError> {
        let session_id = SessionId::new(execution_id)?;
        let state = self
            .managed_runtime
            .state_for(execution_id)
            .ok_or(ObserveError::ExecutionNotFound)?;
        let previous_cursor = self.managed_runtime.tty_cursor_for(execution_id);
        let observed = match self
            .observe(&session_id, state, previous_cursor, ScreenRead::WhenRepainted)
            .await
        {
            Ok(observed) => observed,
            Err(error) => {
                if error.is_definitive_loss() {
                    self.managed_runtime
                        .observe_tty_state(execution_id, SnapshotState::Lost);
                }
                return Err(error);
            }
        };
        self.managed_runtime
            .refresh_tty(TtyUpdate {
                execution_id: execution_id.to_owned(),
                command: command.to_owned(),
                cwd: None,
                state: observed.state,
                output: observed.output,
                replay_output: Some(observed.replay_output),
                next_cursor: Some(observed.next_cursor),
                output_incomplete: observed.output_incomplete,
                error_name: observed.timed_out.then(|| TIMEOUT_EXPIRED.to_owned()),
                max_output_bytes: self.max_output_bytes,
                published_running: true,
                capacity_reserved: false,
                replay_capability: Arc::clone(&self.replay_capability),
            })
            .await?;
        Ok(())
    }

    /// Reads one session and says what it is and what it wrote.
    ///
    /// Where reading picks up from is the cursor the registry kept, and failing that whatever
    /// the session itself offers: the first byte still kept when output was dropped, else the
    /// first byte nobody has read, else where the session has written to, which is to say
    /// nothing at all. A gap is honoured twice, because a cursor the registry kept can name
    /// output that is gone since.
    ///
    /// # Errors
    ///
    /// See [`ObserveError`].
    pub async fn observe(
        &mut self,
        session_id: &SessionId,
        current_state: SnapshotState,
        previous_cursor: Option<TtyCursor>,
        screen: ScreenRead,
    ) -> Result<Observation, ObserveError> {
        let held = self.reload_authority(session_id).await?;
        let authority = held.claim().clone();
        let inspected = self
            .execute(ActionRequest::Inspect(InspectRequest {
                session_id: session_id.clone(),
                authority: Some(authority.clone()),
            }))
            .await;
        let facts = match inspected {
            ActionOutcome::Failure(failure) => return Err(map_terminal_failure(failure.code)),
            ActionOutcome::Success(ActionResult::Inspect(value)) => value.session,
            ActionOutcome::Success(_) => return Err(ObserveError::InvalidTerminalResult),
        };

        let mut output_incomplete = false;
        let mut cursor = if let Some(value) = previous_cursor {
            raw_cursor(value)?
        } else if let Some(gap) = facts.output.raw_gap() {
            output_incomplete = true;
            gap.available_from()
        } else if let Some(range) = facts.output.unread_range() {
            range.start()
        } else {
            facts.output.cursor()
        };
        if let Some(gap) = facts.output.raw_gap()
            && cursor < gap.available_from()
        {
            cursor = gap.available_from();
            output_incomplete = true;
        }

        let target = facts.output.cursor();
        let mut observed_state = snapshot_state(&facts, None);
        let mut replay_output = Vec::new();
        while cursor < target {
            let read = self
                .execute(ActionRequest::Read(ReadRequest {
                    session_id: session_id.clone(),
                    cursor,
                    authority: Some(authority.clone()),
                }))
                .await;
            let result = match read {
                ActionOutcome::Failure(failure) => return Err(map_terminal_failure(failure.code)),
                ActionOutcome::Success(ActionResult::Read(value)) => value,
                ActionOutcome::Success(_) => return Err(ObserveError::InvalidTerminalResult),
            };
            replay_output.extend_from_slice(result.output());
            let next = result
                .raw_range()
                .map_or_else(|| result.session().output.cursor(), RawRange::end);
            observed_state = snapshot_state(result.session(), None);
            if next <= cursor {
                return Err(ObserveError::TerminalReadDidNotAdvance);
            }
            cursor = next;
        }

        observed_state = self
            .resolve_completed_status(session_id, observed_state, &authority)
            .await?;

        let repainted = replay_output.contains(&ESCAPE);
        let show_screen = match screen {
            ScreenRead::WhenRepainted => repainted,
            ScreenRead::Always => true,
            ScreenRead::Never => false,
        };
        let output = if show_screen {
            self.current_screen_text(session_id, &authority).await?.into_bytes()
        } else {
            replay_output.clone()
        };
        Ok(Observation {
            state: reconcile_observed_state(current_state, observed_state),
            output,
            replay_output,
            next_cursor: TtyCursor {
                segment: cursor.segment(),
                offset: cursor.offset(),
            },
            output_incomplete,
            timed_out: facts.timed_out,
            repainted,
        })
    }

    /// Registers the sessions this session owns that the registry has not seen.
    ///
    /// A session the registry already knows a backend for is left alone, and so is a closed
    /// one. The delivery a registration reserves is cancelled straight away: this is catching
    /// up on a session that was already running, so there is nothing anybody is waiting to be
    /// shown.
    ///
    /// # Errors
    ///
    /// See [`ObserveError`].
    pub async fn sync_owned(&mut self) -> Result<(), ObserveError> {
        let catalog_authority = self.reload_owner_catalog_authority().await?;
        let listed = self
            .execute(ActionRequest::List(ListFilters {
                owner_authority: Some(catalog_authority),
                ..ListFilters::default()
            }))
            .await;
        let sessions = match listed {
            ActionOutcome::Failure(failure) => return Err(map_terminal_failure(failure.code)),
            ActionOutcome::Success(ActionResult::List(value)) => value,
            ActionOutcome::Success(_) => return Err(ObserveError::InvalidTerminalResult),
        };
        for facts in sessions.as_slice() {
            if facts.lifecycle == Lifecycle::Closed
                || self.managed_runtime.backend_for(facts.session_id.as_str()).is_some()
            {
                continue;
            }
            let held = self.reload_authority(&facts.session_id).await?;
            let inspected = self
                .execute(ActionRequest::Inspect(InspectRequest {
                    session_id: facts.session_id.clone(),
                    authority: Some(held.claim().clone()),
                }))
                .await;
            let inspect = match inspected {
                ActionOutcome::Failure(failure) => return Err(map_terminal_failure(failure.code)),
                ActionOutcome::Success(ActionResult::Inspect(value)) => *value,
                ActionOutcome::Success(_) => return Err(ObserveError::InvalidTerminalResult),
            };
            let Some(command) = inspect.command else {
                continue;
            };
            let observed = self
                .observe(
                    &facts.session_id,
                    snapshot_state(facts, None),
                    None,
                    ScreenRead::WhenRepainted,
                )
                .await?;
            let prepared = self
                .managed_runtime
                .register_tty(TtyUpdate {
                    execution_id: facts.session_id.as_str().to_owned(),
                    command: command.as_str().to_owned(),
                    cwd: Some(inspect.cwd.as_str().to_owned()),
                    state: observed.state,
                    output: observed.output,
                    replay_output: Some(observed.replay_output),
                    next_cursor: Some(observed.next_cursor),
                    output_incomplete: observed.output_incomplete,
                    error_name: observed.timed_out.then(|| TIMEOUT_EXPIRED.to_owned()),
                    max_output_bytes: self.max_output_bytes,
                    published_running: true,
                    capacity_reserved: false,
                    replay_capability: self.replay_capability.clone(),
                })
                .await?;
            self.managed_runtime
                .cancel_delivery(&prepared.snapshot.execution_id, prepared.reservation_id)?;
        }
        Ok(())
    }

    /// Indexes a native session this durable session started whose owning
    /// process has ended, so a later process answers for it with its lost
    /// state and the output it left rather than reaching for a receiver that
    /// went with its owner.
    ///
    /// The terminal host that ran it is gone, so the session is read from the
    /// record it filed; nothing is asked of a host and nothing is written to
    /// the session. A session filed for another durable session, a tmux
    /// session, or one not filed as lost is left unindexed, and `false` says
    /// so.
    ///
    /// # Errors
    ///
    /// See [`ObserveError`].
    pub async fn index_ended_owner(&mut self, session_id: &SessionId) -> Result<bool, ObserveError> {
        let Ok(record) = load_record(self.owner, session_id).await else {
            return Ok(false);
        };
        if record.owner_session_id != self.durable_session_id
            || record.backend != Backend::Native
            || record.lifecycle != Lifecycle::Lost
        {
            return Ok(false);
        }
        let Some(command) = record.command.clone() else {
            return Ok(false);
        };
        let cwd = record.cwd.clone();
        let end = record.output_cursor;
        let mut cursor = record.available_from;
        let mut output_incomplete = record.raw_gap.is_some();
        let mut durable = DurableSession::resume(record, self.owner.duplicate(), None, Options::default());
        let mut replay_output = Vec::new();
        while cursor < end {
            let page = durable
                .read(cursor, ENDED_OWNER_READ_BYTES)
                .await
                .map_err(|_| ObserveError::TerminalSessionLost)?;
            output_incomplete |= page.gap.is_some();
            let Some(range) = page.range else {
                break;
            };
            replay_output.extend_from_slice(&page.output);
            cursor = range.end();
        }
        let prepared = self
            .managed_runtime
            .register_tty(TtyUpdate {
                execution_id: session_id.as_str().to_owned(),
                command,
                cwd: Some(cwd),
                state: SnapshotState::Lost,
                output: replay_output.clone(),
                replay_output: Some(replay_output),
                next_cursor: Some(TtyCursor {
                    segment: cursor.segment(),
                    offset: cursor.offset(),
                }),
                output_incomplete,
                error_name: None,
                max_output_bytes: self.max_output_bytes,
                published_running: true,
                capacity_reserved: false,
                replay_capability: self.replay_capability.clone(),
            })
            .await?;
        self.managed_runtime
            .cancel_delivery(&prepared.snapshot.execution_id, prepared.reservation_id)?;
        Ok(true)
    }

    /// Asks what a session that only says it finished actually exited with.
    ///
    /// The wait is given a ceiling of one millisecond because it is not waiting for anything:
    /// the session has already ended, and this is only how its status is asked for. A wait that
    /// fails leaves the state as it was, since not learning the exit status is not learning the
    /// session is gone.
    async fn resolve_completed_status(
        &mut self,
        session_id: &SessionId,
        state: SnapshotState,
        authority: &AuthorityClaim,
    ) -> Result<SnapshotState, ObserveError> {
        let SnapshotState::Completed(status) = state else {
            return Ok(state);
        };
        if status != CommandStatus::Finished {
            return Ok(state);
        }
        let waited = self
            .execute(ActionRequest::Wait(WaitRequest {
                session_id: session_id.clone(),
                return_when: ReturnCondition::Exit,
                safety_ceiling_ms: IMMEDIATE_WAIT_CEILING_MS,
                authority: Some(authority.clone()),
            }))
            .await;
        match waited {
            ActionOutcome::Failure(_) => Ok(state),
            ActionOutcome::Success(ActionResult::Wait(value)) => {
                Ok(snapshot_state(&value.session, Some(value.outcome)))
            }
            ActionOutcome::Success(_) => Err(ObserveError::InvalidTerminalResult),
        }
    }

    /// Reads the screen a session is showing, as text.
    async fn current_screen_text(
        &mut self,
        session_id: &SessionId,
        authority: &AuthorityClaim,
    ) -> Result<String, ObserveError> {
        let screen = self
            .execute(ActionRequest::Screen(ScreenRequest {
                session_id: session_id.clone(),
                authority: Some(authority.clone()),
            }))
            .await;
        let snapshot = match screen {
            ActionOutcome::Failure(failure) => return Err(map_terminal_failure(failure.code)),
            ActionOutcome::Success(ActionResult::Screen(value)) => value.snapshot,
            ActionOutcome::Success(_) => return Err(ObserveError::InvalidTerminalResult),
        };
        Ok(render_screen_text(&snapshot))
    }

    /// Runs one terminal action.
    async fn execute(&mut self, request: ActionRequest) -> ActionOutcome {
        action_executor::execute(self.terminal_client, Some(self.cancel), request).await
    }

    /// Reads back the authority one of this session's terminals is held under.
    async fn reload_authority(&mut self, session_id: &SessionId) -> Result<HeldClaim, ObserveError> {
        let workspace_root =
            AuthorityText::new(self.workspace_root.as_str()).expect("an absolute path is already bounded text");
        Ok(reload_owner_authority_claim(
            self.owner,
            OwnerAuthorityReload {
                terminal_session_id: session_id.clone(),
                profile_user: self.profile_user.clone(),
                durable_session_id: self.durable_session_id.clone(),
                workspace_root,
                transport_role: self.transport_role,
                actor: ActorRole::Agent,
            },
        )
        .await?)
    }

    /// Reads back the claim that says which terminals are this session's.
    async fn reload_owner_catalog_authority(&mut self) -> Result<OwnerCatalogAuthorityClaim, ObserveError> {
        Ok(load_or_create_owner_catalog_claim(
            self.owner,
            OwnerCatalogAuthorityReload {
                profile_user: self.profile_user.clone(),
                durable_session_id: self.durable_session_id.clone(),
                workspace_root: self.workspace_root.clone(),
                transport_role: self.transport_role,
                actor: ActorRole::Agent,
            },
            self.entropy,
            self.clock,
            self.timer,
            self.cancel,
        )
        .await?)
    }
}

/// What a session's facts, and what a wait made of them, amount to.
///
/// A session that is still running is running whatever a wait said, unless the wait said it
/// ended; one that exited ended, with the status the wait gave if it gave one; one that was
/// closed is stopped, and only carries a status if a wait learned one.
#[must_use]
pub fn snapshot_state(facts: &SessionFacts, outcome: Option<ReturnOutcome>) -> SnapshotState {
    let status = outcome.and_then(status_from_outcome);
    match facts.lifecycle {
        Lifecycle::Starting | Lifecycle::Running => status.map_or(SnapshotState::Running, SnapshotState::Completed),
        Lifecycle::Exited => SnapshotState::Completed(status.unwrap_or(CommandStatus::Finished)),
        Lifecycle::Lost => SnapshotState::Lost,
        Lifecycle::Closed => SnapshotState::Stopped(status),
    }
}

/// What to file, given what the registry held and what was just seen.
///
/// An observation only ever refines: a run the registry already has an ending for keeps it, and
/// the one thing an observation may sharpen is an ending that says only that the run finished.
fn reconcile_observed_state(current: SnapshotState, observed: SnapshotState) -> SnapshotState {
    match current {
        SnapshotState::Running => observed,
        SnapshotState::Completed(CommandStatus::Finished) => match observed {
            SnapshotState::Completed(CommandStatus::Finished) => current,
            SnapshotState::Completed(_) => observed,
            SnapshotState::Running | SnapshotState::Stopped(_) | SnapshotState::Lost => current,
        },
        SnapshotState::Completed(_) | SnapshotState::Stopped(_) | SnapshotState::Lost => current,
    }
}

/// The status a wait's outcome names, when it names one at all.
fn status_from_outcome(outcome: ReturnOutcome) -> Option<CommandStatus> {
    match outcome {
        ReturnOutcome::Exited(code) => Some(CommandStatus::ExitCode(i64::from(code))),
        ReturnOutcome::Signal(signal) => Some(CommandStatus::Signal(u32::from(signal.get()))),
        ReturnOutcome::Started
        | ReturnOutcome::ConditionMet
        | ReturnOutcome::SafetyCeiling
        | ReturnOutcome::Cancelled => None,
    }
}

/// A screen as the text it is showing.
///
/// Trailing blank rows and trailing blank columns are left off, because a full-screen repaint
/// is mostly blanks and none of them are output anybody wrote. The second column of a wide
/// character contributes nothing, since the character itself already carries both.
fn render_screen_text(snapshot: &RenderSnapshot) -> String {
    let columns = usize::from(snapshot.dimensions().columns());
    let rows = usize::from(snapshot.dimensions().rows());
    let cells = snapshot.cells();
    let mut last_nonempty_row = None;
    for row in 0..rows {
        if cells[row * columns..][..columns].iter().any(occupies_cell) {
            last_nonempty_row = Some(row);
        }
    }
    let Some(last) = last_nonempty_row else {
        return String::new();
    };
    let mut text = String::new();
    for row in 0..=last {
        let row_cells = &cells[row * columns..][..columns];
        let last_column = row_cells.iter().rposition(occupies_cell).map_or(0, |column| column + 1);
        if row != 0 {
            text.push('\n');
        }
        for cell in &row_cells[..last_column] {
            match cell.kind {
                CellKind::Blank => text.push(' '),
                CellKind::Single | CellKind::Wide => text.push_str(&cell.text),
                CellKind::Continuation => {}
            }
        }
    }
    text
}

/// Whether a cell holds a character of its own.
fn occupies_cell(cell: &RenderCell) -> bool {
    matches!(cell.kind, CellKind::Single | CellKind::Wide)
}

/// The cursor the registry kept, as a cursor a terminal action is taken with.
///
/// Here a segment is the one thing a raw cursor does promise, so a registry cursor that names
/// no segment is refused.
fn raw_cursor(cursor: TtyCursor) -> Result<RawCursor, ObserveError> {
    let segment = NonZeroU64::new(cursor.segment).ok_or(ObserveError::InvalidTtyCursor)?;
    Ok(RawCursor::new(segment, cursor.offset))
}

/// What a refused terminal action means for an observation.
///
/// Only the three refusals that say the session or the right to look at it is gone are
/// definitive; everything else is this one attempt failing.
fn map_terminal_failure(code: StructuredErrorCode) -> ObserveError {
    match code {
        StructuredErrorCode::SessionNotFound => ObserveError::TerminalSessionNotFound,
        StructuredErrorCode::SessionLost => ObserveError::TerminalSessionLost,
        StructuredErrorCode::AuthorityDenied | StructuredErrorCode::AuthorityRetired => {
            ObserveError::TerminalAuthorityLost
        }
        StructuredErrorCode::Cancelled => ObserveError::Cancelled,
        _ => ObserveError::TerminalObservationFailed,
    }
}

#[cfg(test)]
mod tests;
