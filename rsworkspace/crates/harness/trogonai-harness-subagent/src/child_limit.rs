//! The limits on a root session's children that refuse a request outright.
//!
//! Each of these is reached by what the session already holds, not by anything
//! wrong with the call, so sending the same call again gets the same refusal.
//! They are named apart from `host_failure`, which says "try again", because a
//! model told to retry one of these retries without end.

/// A limit on a root session's children that refused a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChildLimit {
    /// The root already holds as many child sessions as its registry may.
    ///
    /// Finished children stay in the registry so their operations still
    /// replay, so nothing the model does in this session frees an entry.
    ChildCount,
    /// The root already has as many children running a turn as it allows.
    ///
    /// Frees up as soon as one of them finishes, fails or is cancelled.
    RunningChildren,
    /// The root is holding as many uncollected child continuations as it may.
    ///
    /// Frees up once the parent collects the results it is waiting on.
    WaitingChildren,
}

impl ChildLimit {
    /// Every limit, for a reader that maps codes back.
    pub const ALL: [Self; 3] = [Self::ChildCount, Self::RunningChildren, Self::WaitingChildren];

    /// The `error_code` this refusal is reported under.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::ChildCount => "child_limit_reached",
            Self::RunningChildren => "too_many_running_children",
            Self::WaitingChildren => "too_many_waiting_children",
        }
    }

    /// The limit a reported `error_code` names, if it names one.
    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|limit| limit.code() == code)
    }

    /// What the model is told to do instead of sending the call again.
    #[must_use]
    pub const fn guidance(self) -> &'static str {
        match self {
            Self::ChildCount => {
                "This session already holds the most child sessions it may, and finished children still count, so no new child can be created. Do not retry. Send more work to a persistent child you already created (request action message with its agent name), or do the work directly."
            }
            Self::RunningChildren => {
                "This session already has the most children running at once that it allows. Do not resend this in the same batch. Wait for a running child to finish (its call returns, or command.inspect with wait), or cancel one with command.lifecycle, then start this one."
            }
            Self::WaitingChildren => {
                "This session is holding the most child results it has not collected yet. Collect the results of the children already started before starting another."
            }
        }
    }
}

#[cfg(test)]
mod tests;
