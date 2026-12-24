//! What a terminal session starts, and when it answers.

use serde::{Deserialize, Serialize};

use std::num::NonZeroU64;

use crate::text::{MatchPattern, NotBoundedTextError, ShellPath};
use trogonai_harness_permissions::shell_invocation::ShellSpec as Settled;

/// What is running a terminal session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    /// A pty this process owns.
    Native,
    /// A tmux session, which outlives this process.
    Tmux,
}

impl Backend {
    /// The name this backend is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Tmux => "tmux",
        }
    }
}

/// How long a terminal session is kept.
///
/// One answer, because a terminal session is written down before it starts and is still there
/// to be found afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistenceLevel {
    /// Written down, and still there after a restart.
    #[default]
    Durable,
}

/// How often something is checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "PollScheduleWire", into = "PollScheduleWire")]
pub struct PollSchedule {
    interval: NonZeroU64,
}

impl PollSchedule {
    /// A check every `interval_ms` milliseconds.
    #[must_use]
    pub const fn every_ms(interval: NonZeroU64) -> Self {
        Self { interval }
    }

    /// How long between checks, in milliseconds.
    #[must_use]
    pub const fn interval_ms(self) -> u64 {
        self.interval.get()
    }
}

/// When a request that starts a terminal session answers.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "ReturnConditionWire", into = "ReturnConditionWire")]
pub enum ReturnCondition {
    /// As soon as the session exists.
    Started,
    /// When the child ends.
    Exit,
    /// When the session has written nothing for this long, in milliseconds.
    Quiet(NonZeroU64),
    /// When this turns up in the session's output.
    Match(MatchPattern),
}

impl ReturnCondition {
    /// Whether the answer comes back without waiting for anything.
    #[must_use]
    pub const fn is_immediate(&self) -> bool {
        matches!(self, Self::Started)
    }
}

/// The shell a terminal session starts.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "ShellSpecWire", into = "ShellSpecWire")]
pub enum ShellSpec {
    /// Whatever shell the person logs in with.
    UserLogin,
    /// A named program.
    Executable {
        /// Where it lives.
        path: ShellPath,
        /// Whether to start it without reading the person's shell profile.
        clean_start: bool,
    },
}

/// Turns what a shell profile resolved to into what a start request carries.
///
/// The two `ShellSpec` types name the same shapes for different reasons: the
/// one a profile resolves to is a path the host's own filesystem gave back,
/// while the one a request carries is text bounded the way every other field
/// on a request is. This is where a resolved path is asked to fit that bound.
impl TryFrom<trogonai_harness_permissions::shell_invocation::ShellSpec> for ShellSpec {
    type Error = NotBoundedTextError;

    fn try_from(spec: trogonai_harness_permissions::shell_invocation::ShellSpec) -> Result<Self, Self::Error> {
        Ok(match spec {
            Settled::UserLogin => Self::UserLogin,
            Settled::Executable { path, clean_start } => Self::Executable {
                path: ShellPath::new(path.to_string_lossy().into_owned())?,
                clean_start,
            },
        })
    }
}

/// A poll as it is written down, which is a number and no promise.
#[derive(Serialize, Deserialize)]
struct PollScheduleWire {
    interval_ms: u64,
}

/// A schedule that never comes round.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("something checked every no milliseconds is never checked")]
struct InvalidScheduleError;

impl TryFrom<PollScheduleWire> for PollSchedule {
    type Error = InvalidScheduleError;

    fn try_from(wire: PollScheduleWire) -> Result<Self, Self::Error> {
        NonZeroU64::new(wire.interval_ms)
            .map(Self::every_ms)
            .ok_or(InvalidScheduleError)
    }
}

impl From<PollSchedule> for PollScheduleWire {
    fn from(schedule: PollSchedule) -> Self {
        Self {
            interval_ms: schedule.interval_ms(),
        }
    }
}

/// A condition as it is written down.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReturnConditionWire {
    Started {},
    Exit {},
    Quiet(u64),
    Match(MatchPattern),
}

/// A quiet spell of no length at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("waiting for quiet waits for some length of it")]
struct InvalidReturnConditionError;

impl TryFrom<ReturnConditionWire> for ReturnCondition {
    type Error = InvalidReturnConditionError;

    fn try_from(wire: ReturnConditionWire) -> Result<Self, Self::Error> {
        Ok(match wire {
            ReturnConditionWire::Started {} => Self::Started,
            ReturnConditionWire::Exit {} => Self::Exit,
            ReturnConditionWire::Quiet(ms) => Self::Quiet(NonZeroU64::new(ms).ok_or(InvalidReturnConditionError)?),
            ReturnConditionWire::Match(pattern) => Self::Match(pattern),
        })
    }
}

impl From<ReturnCondition> for ReturnConditionWire {
    fn from(condition: ReturnCondition) -> Self {
        match condition {
            ReturnCondition::Started => Self::Started {},
            ReturnCondition::Exit => Self::Exit {},
            ReturnCondition::Quiet(ms) => Self::Quiet(ms.get()),
            ReturnCondition::Match(pattern) => Self::Match(pattern),
        }
    }
}

/// A shell as it is written down.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ShellSpecWire {
    UserLogin {},
    Executable { path: ShellPath, clean_start: bool },
}

impl From<ShellSpecWire> for ShellSpec {
    fn from(wire: ShellSpecWire) -> Self {
        match wire {
            ShellSpecWire::UserLogin {} => Self::UserLogin,
            ShellSpecWire::Executable { path, clean_start } => Self::Executable { path, clean_start },
        }
    }
}

impl From<ShellSpec> for ShellSpecWire {
    fn from(shell: ShellSpec) -> Self {
        match shell {
            ShellSpec::UserLogin => Self::UserLogin {},
            ShellSpec::Executable { path, clean_start } => Self::Executable { path, clean_start },
        }
    }
}

#[cfg(test)]
mod tests;
