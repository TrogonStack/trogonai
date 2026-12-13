//! Two-phase start admission and notice bookkeeping, layered over
//! [`crate::client::Runtime`].

use trogonai_harness_contracts::ShellProfile;
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::shell_invocation::{self, InvocationError};
use trogonai_harness_types::SessionId;

use crate::attention::ActorRole;
use crate::authority::{AllowedControls, Principal, TerminalLifetime, TransportRole};
use crate::client::{AdmissionError, Completion, CompletionKind};
use crate::message::{CorrelationId, MessagePayload};
use crate::operation::{
    AuthorityPreparation, MissingTerminalAuthorityError, ProofSource, UnmintableAuthorityError, mint_start_persistence,
};
use crate::request::{ActionRequest, MisplacedPersistenceError, StartRequest, StartTarget, StartWait};
use crate::result::{ActionOutcome, ActionResult, StructuredErrorCode};
use crate::shell::{Backend, ShellSpec};
use crate::text::{AbsolutePath, AuthorityText, CommandText, NotBoundedTextError};

use crate::constants::MAX_PENDING;

/// Whether a request to open a terminal was taken up or refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpenIntentAdmission {
    /// Nothing else was pending; this one is now.
    Accepted,
    /// Something else is already pending; this one was refused.
    Occupied,
}

/// How a runtime's life ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeinitDisposition {
    /// Nothing was left outstanding.
    Settled,
    /// Something was still pending, and got dropped.
    Abnormal,
}

/// What a caller asks this runtime to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admission {
    /// The profile the session will run under.
    pub profile_user: AuthorityText,
    /// The session opening the terminal.
    pub durable_session_id: SessionId,
    /// Where the command runs.
    pub workspace_root: AbsolutePath,
    /// The command to start.
    pub command: CommandText,
}

/// Why a start could not be admitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AdmitError {
    /// This runtime already holds as many pending starts as it will at once.
    #[error("this runtime already holds as many pending starts as it will")]
    TooManyPending,
    /// The facts handed in do not add up to authority a session can be
    /// opened under.
    #[error(transparent)]
    Authority(#[from] UnmintableAuthorityError),
    /// No shell could be resolved for this start.
    #[error(transparent)]
    Shell(#[from] InvocationError),
    /// The shell resolved for this start is not one a request can carry.
    #[error(transparent)]
    ShellPath(#[from] NotBoundedTextError),
    /// The persistence minted for this start does not belong to it.
    #[error(transparent)]
    Misplaced(#[from] MisplacedPersistenceError),
    /// The request built for this start shows no authority.
    #[error(transparent)]
    NoAuthorityShown(#[from] MissingTerminalAuthorityError),
    /// The client this runtime handed the request to refused it.
    #[error(transparent)]
    Admission(#[from] AdmissionError),
}

/// A start this runtime has admitted but not yet reported as final.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Pending {
    correlation_id: CorrelationId,
    command: CommandText,
    starting_pending: bool,
    completion: Option<Completion>,
}

impl Pending {
    fn new(correlation_id: CorrelationId, command: CommandText) -> Self {
        Self {
            correlation_id,
            command,
            starting_pending: true,
            completion: None,
        }
    }
}

/// Which half of a [`Notice`]'s life it reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NoticePhase {
    /// The command has been admitted but nothing further is known.
    Starting,
    /// The command has a running session, or has failed outright.
    Final,
}

/// One thing a caller polling this runtime learns about a pending start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// The command was admitted.
    Starting {
        /// Which start this reports.
        correlation_id: CorrelationId,
        /// The command that was admitted.
        command: CommandText,
    },
    /// The command is now a running session.
    Running {
        /// Which start this reports.
        correlation_id: CorrelationId,
        /// The command that was started.
        command: CommandText,
        /// The session it started as.
        session_id: SessionId,
    },
    /// The command failed to start.
    Failed {
        /// Which start this reports.
        correlation_id: CorrelationId,
        /// The command that failed.
        command: CommandText,
        /// Why it failed.
        code: StructuredErrorCode,
    },
}

impl Notice {
    /// Which start this notice reports.
    #[must_use]
    pub fn correlation_id(&self) -> CorrelationId {
        match self {
            Self::Starting { correlation_id, .. }
            | Self::Running { correlation_id, .. }
            | Self::Failed { correlation_id, .. } => *correlation_id,
        }
    }

    /// Which half of this notice's life it reports.
    #[must_use]
    pub fn phase(&self) -> NoticePhase {
        match self {
            Self::Starting { .. } => NoticePhase::Starting,
            Self::Running { .. } | Self::Failed { .. } => NoticePhase::Final,
        }
    }
}

/// The in-process terminal runtime: admission, notices, one open intent.
#[derive(Debug, Default)]
pub struct Runtime {
    pending: Vec<Pending>,
    open_intent: Option<SessionId>,
}

impl Runtime {
    /// Ends this runtime's life, asserting nothing was left outstanding.
    ///
    /// Replaces `deinitSettled`, folding in what `deinitEmpty` reset: Rust
    /// drops what this owns once it goes out of scope.
    pub fn close(&mut self) -> DeinitDisposition {
        if self.pending.is_empty() {
            self.open_intent = None;
            return DeinitDisposition::Settled;
        }
        self.abandon("graceful_exit_invariant");
        DeinitDisposition::Abnormal
    }

    /// Ends this runtime's life, dropping whatever was still pending.
    ///
    /// Replaces `deinitAbnormal`.
    pub fn abandon(&mut self, reason: &str) {
        let _ = reason;
        self.pending.clear();
        self.open_intent = None;
    }

    /// Admits `session_id` as the one open intent this runtime holds, unless
    /// one is already pending.
    pub fn request_open(&mut self, session_id: SessionId) -> OpenIntentAdmission {
        if self.open_intent.is_some() {
            return OpenIntentAdmission::Occupied;
        }
        self.open_intent = Some(session_id);
        OpenIntentAdmission::Accepted
    }

    /// The session id an open intent names, if one is pending.
    #[must_use]
    pub fn pending_open_intent(&self) -> Option<&SessionId> {
        self.open_intent.as_ref()
    }

    /// Takes the pending open intent, leaving none behind.
    pub fn take_open_intent(&mut self) -> Option<SessionId> {
        self.open_intent.take()
    }

    /// Marks the notice for `correlation_id` at `phase` as delivered.
    ///
    /// A starting notice moves the pending entry past its starting phase; a final notice
    /// removes it.
    pub fn acknowledge_notice(&mut self, correlation_id: CorrelationId, phase: NoticePhase) {
        let Some(index) = self
            .pending
            .iter()
            .position(|pending| pending.correlation_id == correlation_id)
        else {
            // Only a pending correlation id is ever acknowledged; any other has
            // nothing left to mark.
            return;
        };
        match phase {
            NoticePhase::Starting => {
                debug_assert!(self.pending[index].starting_pending);
                self.pending[index].starting_pending = false;
            }
            NoticePhase::Final => {
                debug_assert!(!self.pending[index].starting_pending);
                debug_assert!(self.pending[index].completion.is_some());
                self.pending.remove(index);
            }
        }
    }

    /// Whether anything is pending.
    #[must_use]
    pub fn has_accepted_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// How many starts are pending.
    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Mints the authority `input` runs under, resolves its shell, and hands
    /// the resulting start request to `terminal_client`.
    ///
    /// What it assembles does have reference counterparts, individually.
    ///
    /// # Errors
    ///
    /// See [`AdmitError`].
    pub fn admit(
        &mut self,
        terminal_client: &mut crate::client::Runtime<'_>,
        entropy: &mut impl ProofSource,
        input: Admission,
    ) -> Result<CorrelationId, AdmitError> {
        if self.pending.len() == MAX_PENDING {
            return Err(AdmitError::TooManyPending);
        }
        let workspace_root_text = input.workspace_root.to_authority_text();
        let principal = Principal {
            profile_user: input.profile_user,
            durable_session_id: input.durable_session_id,
            workspace_root: workspace_root_text.clone(),
            cwd: workspace_root_text,
            transport_role: TransportRole::Interactive,
            backend: Backend::Native,
            lifetime: TerminalLifetime::Session,
        };
        let preparation = AuthorityPreparation {
            principal,
            actor: ActorRole::Human,
            controls: AllowedControls::full(),
            repeated_probes: Vec::new(),
        };
        let persistence = mint_start_persistence(entropy, preparation)?;
        let shell = ShellSpec::try_from(shell_invocation::profile_shell(
            None,
            ShellProfile::User,
            TargetOs::current(),
        )?)?;
        let request = StartRequest::new(
            input.workspace_root,
            StartTarget::Command {
                command: input.command.clone(),
                wait: StartWait::Started,
            },
            shell,
            Backend::Native,
            None,
            None,
            Some(persistence),
        )?;
        let request = ActionRequest::Start(Box::new(request));
        request.shows_authority()?;
        let correlation_id = terminal_client.next_correlation_id();
        terminal_client.admit(correlation_id, request)?;
        self.pending.push(Pending::new(correlation_id, input.command));
        Ok(correlation_id)
    }

    /// The next thing there is to learn about an admitted start, if anything.
    ///
    /// A pending entry that has not yet had its starting notice acknowledged is reported first,
    /// before its completion is asked for at all. Once a completion is in hand, an
    /// indeterminate one is not fabricated into a failure and not discarded: it is kept exactly
    /// as taken, and the search moves on to whatever else is pending, so a later, authoritative
    /// result is never starved by an earlier one that never resolved.
    pub fn next_notice(&mut self, terminal_client: &mut crate::client::Runtime<'_>) -> Option<Notice> {
        for pending in &mut self.pending {
            if pending.starting_pending {
                return Some(Notice::Starting {
                    correlation_id: pending.correlation_id,
                    command: pending.command.clone(),
                });
            }
            if pending.completion.is_none() {
                pending.completion = terminal_client.take_completion_for(pending.correlation_id);
                if pending.completion.is_none() {
                    continue;
                }
            }
            if let Some(notice) = final_notice(pending) {
                return Some(notice);
            }
        }
        None
    }
}

/// The notice a pending entry's completion amounts to, if it says anything
/// final at all.
///
/// An indeterminate completion answers `None` rather than being read as a failure: a lost
/// connection or a call-off is not the host saying the start failed, only that this client
/// never learned what became of it.
fn final_notice(pending: &Pending) -> Option<Notice> {
    let completion = pending.completion.as_ref()?;
    if completion.kind != CompletionKind::Response {
        return None;
    }
    let frame = completion.frame.as_ref()?;
    let MessagePayload::Response(outcome) = frame.payload() else {
        return None;
    };
    match outcome.as_ref() {
        ActionOutcome::Success(ActionResult::Start(start)) => Some(Notice::Running {
            correlation_id: pending.correlation_id,
            command: pending.command.clone(),
            session_id: start.session.session_id.clone(),
        }),
        ActionOutcome::Success(_) => None,
        ActionOutcome::Failure(failure) => Some(Notice::Failed {
            correlation_id: pending.correlation_id,
            command: pending.command.clone(),
            code: failure.code,
        }),
    }
}

/// Which of a pending entry's phases best names where it is right now.
#[allow(
    dead_code,
    reason = "nothing calls abandon's deferred debug trace yet, so this has \
              no caller outside its own tests until that trace is wired up"
)]
fn pending_phase(pending: &Pending) -> &'static str {
    if pending.starting_pending {
        return "starting_notice";
    }
    if pending.completion.is_none() {
        return "awaiting_host_result";
    }
    if final_notice(pending).is_some() {
        "final_notice"
    } else {
        "indeterminate_completion"
    }
}

#[cfg(test)]
mod tests;
