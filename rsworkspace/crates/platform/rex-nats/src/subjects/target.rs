//! Subject target positions shared by request builders and method metadata.

use std::fmt;

use super::{BlockKey, SessionKey, WindowKey};

/// The optional session, window, or block a request acts on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SubjectTarget {
    Host,
    Session(SessionKey),
    Window(WindowKey),
    Block(BlockKey),
}

impl SubjectTarget {
    pub const fn kind(&self) -> TargetKind {
        TargetKind::of(self)
    }

    pub fn key(&self) -> Option<&str> {
        match self {
            Self::Host => None,
            Self::Session(key) => Some(key.as_str()),
            Self::Window(key) => Some(key.as_str()),
            Self::Block(key) => Some(key.as_str()),
        }
    }
}

impl fmt::Display for SubjectTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Host => f.write_str("host"),
            Self::Session(key) => write!(f, "session.{key}"),
            Self::Window(key) => write!(f, "window.{key}"),
            Self::Block(key) => write!(f, "block.{key}"),
        }
    }
}

/// The target position a method's request subject must carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TargetKind {
    Host,
    HostOrSession,
    Session,
    Window,
    Block,
}

impl TargetKind {
    pub const fn of(target: &SubjectTarget) -> Self {
        match target {
            SubjectTarget::Host => Self::Host,
            SubjectTarget::Session(_) => Self::Session,
            SubjectTarget::Window(_) => Self::Window,
            SubjectTarget::Block(_) => Self::Block,
        }
    }

    pub const fn permits(self, target: &SubjectTarget) -> bool {
        match self {
            Self::Host => matches!(target, SubjectTarget::Host),
            Self::HostOrSession => matches!(target, SubjectTarget::Host | SubjectTarget::Session(_)),
            Self::Session => matches!(target, SubjectTarget::Session(_)),
            Self::Window => matches!(target, SubjectTarget::Window(_)),
            Self::Block => matches!(target, SubjectTarget::Block(_)),
        }
    }
}
