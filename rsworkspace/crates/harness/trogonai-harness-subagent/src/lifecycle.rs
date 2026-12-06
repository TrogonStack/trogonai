//! What a child is doing, and what asking it to stop or start again means.

/// Whether a child is finished when its opening prompt is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// One prompt, then done.
    OneOff,
    /// Stays available for more work after the first prompt settles.
    Persistent,
}

impl Mode {
    /// The spelling this mode is written and hashed under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::OneOff => "one_off",
            Self::Persistent => "persistent",
        }
    }
}

/// What a child is doing right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum State {
    /// Alive with nothing to do.
    Idle,
    /// Has work waiting and has not started it.
    Queued,
    /// Working.
    Running,
    /// Stopped on a permission nobody has answered.
    AwaitingApproval,
    /// Stopped part way through, and could go on.
    Interrupted,
    /// Finished its work.
    Completed,
    /// Stopped because something went wrong.
    Failed,
    /// Stopped because somebody said so.
    Cancelled,
    /// Closed, and kept only to be read.
    Archived,
}

impl State {
    /// The spelling this state is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Queued => "queued",
            Self::Running => "running",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Interrupted => "interrupted",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Archived => "archived",
        }
    }

    /// Whether nothing more will happen to this child without somebody asking.
    #[must_use]
    pub const fn is_settled(self) -> bool {
        match self {
            Self::Idle | Self::Interrupted | Self::Completed | Self::Failed | Self::Cancelled | Self::Archived => true,
            Self::Queued | Self::Running | Self::AwaitingApproval => false,
        }
    }
}

/// What somebody asked to happen to a child.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LifecycleAction {
    /// Stop what it is doing.
    Cancel,
    /// Let it go on from where it stopped.
    Resume,
    /// Archive it.
    Close,
    /// Take it back out of the archive.
    Reopen,
}

impl LifecycleAction {
    /// The spelling this action is written and hashed under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cancel => "cancel",
            Self::Resume => "resume",
            Self::Close => "close",
            Self::Reopen => "reopen",
        }
    }
}

/// The asked-for change does not follow from where the child already is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a child that is {} cannot be asked to {}", .current.label(), .action.label())]
pub struct TransitionError {
    /// Where the child already is.
    pub current: State,
    /// What was asked of it.
    pub action: LifecycleAction,
}

/// What a child that was asked this would be doing next.
///
/// `archived_from` is where a child was before it was archived, which is what
/// reopening puts it back to when nothing is waiting for it.
///
/// # Errors
///
/// [`TransitionError`] when the action does not follow from the current state.
pub fn next_lifecycle_state(
    mode: Mode,
    current: State,
    action: LifecycleAction,
    has_pending_messages: bool,
    archived_from: Option<State>,
) -> Result<State, TransitionError> {
    let refused = TransitionError { current, action };
    match action {
        LifecycleAction::Cancel => match current {
            State::Queued | State::Running | State::AwaitingApproval | State::Interrupted => {
                Ok(if mode == Mode::Persistent {
                    State::Idle
                } else {
                    State::Cancelled
                })
            }
            State::Idle | State::Completed | State::Failed | State::Cancelled | State::Archived => Err(refused),
        },
        LifecycleAction::Resume => match current {
            State::Interrupted => Ok(if has_pending_messages {
                State::Queued
            } else {
                State::Idle
            }),
            State::Queued if has_pending_messages => Ok(State::Queued),
            _ => Err(refused),
        },
        LifecycleAction::Close => {
            if current == State::Archived {
                Err(refused)
            } else {
                Ok(State::Archived)
            }
        }
        LifecycleAction::Reopen => {
            if current != State::Archived {
                return Err(refused);
            }
            if has_pending_messages {
                return Ok(State::Queued);
            }
            Ok(match archived_from.unwrap_or(State::Idle) {
                terminal @ (State::Completed | State::Failed | State::Cancelled) => terminal,
                _ => State::Idle,
            })
        }
    }
}

/// What a child that was in this state before a restart is in after one.
///
/// Live work is never picked back up on its own: a turn that was running when
/// the process went away is interrupted, and somebody has to say to go on.
#[must_use]
pub const fn state_after_restart(state: State) -> State {
    match state {
        State::Queued | State::Running | State::AwaitingApproval => State::Interrupted,
        settled => settled,
    }
}

#[cfg(test)]
mod tests;
