//! What a terminal session is doing, and what may happen to it next.

/// What may be asked of a terminal session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Start a session.
    Start,
    /// Read what a session has written.
    Read,
    /// Read the screen a session is showing.
    Screen,
    /// Write to a session.
    Write,
    /// Wait for a session to reach a condition.
    Wait,
    /// Read what a session is.
    Inspect,
    /// Name the sessions there are.
    List,
    /// Change a session's size.
    Resize,
    /// Send a signal to a session.
    Signal,
    /// Close a session.
    Close,
}

impl Action {
    /// The name this action is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Read => "read",
            Self::Screen => "screen",
            Self::Write => "write",
            Self::Wait => "wait",
            Self::Inspect => "inspect",
            Self::List => "list",
            Self::Resize => "resize",
            Self::Signal => "signal",
            Self::Close => "close",
        }
    }
}

/// Where a terminal session is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lifecycle {
    /// Asked for, with no child running yet.
    Starting,
    /// A child is running.
    Running,
    /// The child ended.
    Exited,
    /// The host went away without saying what became of the child.
    Lost,
    /// Closed, and nothing further will happen to it.
    Closed,
}

/// What happened to a terminal session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LifecycleEvent {
    /// A child started running.
    ChildStarted,
    /// The child ended.
    ChildExited,
    /// The host went away.
    HostLost,
    /// The session was closed.
    Close,
}

/// Something happened that could not have happened where the session was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a terminal session cannot go there from where it is")]
pub struct InvalidLifecycleTransitionError;

/// The name [`InvalidLifecycleTransitionError`] had before every error type ended in `Error`.
pub type InvalidLifecycleTransition = InvalidLifecycleTransitionError;

impl Lifecycle {
    /// Where the session is after `event`.
    ///
    /// # Errors
    ///
    /// [`InvalidLifecycleTransitionError`] when the event could not have happened
    /// where the session is: a child cannot start twice, and nothing at all
    /// happens to a session that is closed.
    pub const fn after(self, event: LifecycleEvent) -> Result<Self, InvalidLifecycleTransitionError> {
        match (self, event) {
            (Self::Starting, LifecycleEvent::ChildStarted) => Ok(Self::Running),
            (Self::Starting | Self::Running, LifecycleEvent::ChildExited) => Ok(Self::Exited),
            (Self::Starting | Self::Running, LifecycleEvent::HostLost) => Ok(Self::Lost),
            (Self::Starting | Self::Running | Self::Exited | Self::Lost, LifecycleEvent::Close) => Ok(Self::Closed),
            _ => Err(InvalidLifecycleTransitionError),
        }
    }

    /// The name this state is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Exited => "exited",
            Self::Lost => "lost",
            Self::Closed => "closed",
        }
    }
}

#[cfg(test)]
mod tests;
