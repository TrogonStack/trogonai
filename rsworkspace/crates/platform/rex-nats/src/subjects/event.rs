//! Durable event subjects and their fixed event vocabulary.

use std::fmt;

use super::{
    BlockKey, EVENTS_ROOT, HOST_ROOT, HostAlias, MAX_SUBJECT_TOKENS, SUBJECT_PREFIX, SUBJECT_VERSION, SessionKey,
    SubjectError, WindowKey,
};

/// Every durable event in the contract's event table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EventKind {
    AdapterStarted,
    AdapterStateReset,
    AdapterStopping,
    SessionCreated,
    SessionDestroyed,
    SessionRenamed,
    SessionViewChanged,
    SessionResyncRequired,
    WindowCreated,
    WindowClosed,
    WindowRenamed,
    WindowActiveChanged,
    BlockCreated,
    BlockClosed,
    BlockRenamed,
    BlockCwdChanged,
    ChildExited,
    ProgramStatusChanged,
    ProgramStatusRemoved,
}

impl EventKind {
    pub const ALL: [Self; 19] = [
        Self::AdapterStarted,
        Self::AdapterStateReset,
        Self::AdapterStopping,
        Self::SessionCreated,
        Self::SessionDestroyed,
        Self::SessionRenamed,
        Self::SessionViewChanged,
        Self::SessionResyncRequired,
        Self::WindowCreated,
        Self::WindowClosed,
        Self::WindowRenamed,
        Self::WindowActiveChanged,
        Self::BlockCreated,
        Self::BlockClosed,
        Self::BlockRenamed,
        Self::BlockCwdChanged,
        Self::ChildExited,
        Self::ProgramStatusChanged,
        Self::ProgramStatusRemoved,
    ];

    pub const fn as_terminal(self) -> &'static str {
        match self {
            Self::AdapterStarted => "started",
            Self::AdapterStateReset => "state_reset",
            Self::AdapterStopping => "stopping",
            Self::SessionCreated => "created",
            Self::SessionDestroyed => "destroyed",
            Self::SessionRenamed => "renamed",
            Self::SessionViewChanged => "view_changed",
            Self::SessionResyncRequired => "resync_required",
            Self::WindowCreated => "created",
            Self::WindowClosed => "closed",
            Self::WindowRenamed => "renamed",
            Self::WindowActiveChanged => "active_changed",
            Self::BlockCreated => "created",
            Self::BlockClosed => "closed",
            Self::BlockRenamed => "renamed",
            Self::BlockCwdChanged => "cwd_changed",
            Self::ChildExited => "child_exited",
            Self::ProgramStatusChanged => "program_status.changed",
            Self::ProgramStatusRemoved => "program_status.removed",
        }
    }

    pub const fn target_kind(self) -> EventTargetKind {
        match self {
            Self::AdapterStarted | Self::AdapterStateReset | Self::AdapterStopping => EventTargetKind::Adapter,
            Self::SessionCreated
            | Self::SessionDestroyed
            | Self::SessionRenamed
            | Self::SessionViewChanged
            | Self::SessionResyncRequired => EventTargetKind::Session,
            Self::WindowCreated | Self::WindowClosed | Self::WindowRenamed | Self::WindowActiveChanged => {
                EventTargetKind::Window
            }
            Self::BlockCreated
            | Self::BlockClosed
            | Self::BlockRenamed
            | Self::BlockCwdChanged
            | Self::ChildExited
            | Self::ProgramStatusChanged
            | Self::ProgramStatusRemoved => EventTargetKind::Block,
        }
    }

    pub fn parse_for(target: EventTargetKind, terminal: &str) -> Result<Self, SubjectError> {
        Self::ALL
            .into_iter()
            .find(|event| event.target_kind() == target && event.as_terminal() == terminal)
            .ok_or_else(|| SubjectError::UnknownEvent {
                event: terminal.to_owned(),
                target,
            })
    }
}

impl fmt::Display for EventKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_terminal())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EventTargetKind {
    Adapter,
    Session,
    Window,
    Block,
}

impl EventTargetKind {
    pub const fn permits(self, target: &EventTarget) -> bool {
        matches!(
            (self, target),
            (Self::Adapter, EventTarget::Adapter)
                | (Self::Session, EventTarget::Session(_))
                | (Self::Window, EventTarget::Window { .. })
                | (Self::Block, EventTarget::Block { .. })
        )
    }
}

/// The target positions an event subject carries.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum EventTarget {
    Adapter,
    Session(SessionKey),
    Window { session: SessionKey, window: WindowKey },
    Block { session: SessionKey, block: BlockKey },
}

impl EventTarget {
    pub const fn kind(&self) -> EventTargetKind {
        match self {
            Self::Adapter => EventTargetKind::Adapter,
            Self::Session(_) => EventTargetKind::Session,
            Self::Window { .. } => EventTargetKind::Window,
            Self::Block { .. } => EventTargetKind::Block,
        }
    }
}

/// A concrete durable event subject.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EventSubject {
    host: HostAlias,
    target: EventTarget,
    event: EventKind,
}

impl EventSubject {
    pub fn new(host: HostAlias, target: EventTarget, event: EventKind) -> Result<Self, SubjectError> {
        if !event.target_kind().permits(&target) {
            return Err(SubjectError::EventTargetNotAllowed {
                event,
                target: target.kind(),
            });
        }
        Ok(Self { host, target, event })
    }

    pub fn parse(subject: &str) -> Result<Self, SubjectError> {
        if subject.is_empty() {
            return Err(SubjectError::Empty);
        }
        let tokens: Vec<&str> = subject.split('.').collect();
        if tokens.len() < 7 {
            return Err(SubjectError::TooFewTokens { count: tokens.len() });
        }
        if tokens.len() > MAX_SUBJECT_TOKENS {
            return Err(SubjectError::TooManyTokens { count: tokens.len() });
        }
        expect(&tokens, 0, SUBJECT_PREFIX)?;
        expect(&tokens, 1, SUBJECT_VERSION)?;
        expect(&tokens, 2, HOST_ROOT)?;
        let host = HostAlias::new(tokens[3])?;
        expect(&tokens, 4, EVENTS_ROOT)?;

        let (target, event_name) = match &tokens[5..] {
            [root, event] if *root == "adapter" => (EventTarget::Adapter, (*event).to_owned()),
            [root, session, event] if *root == "session" => {
                (EventTarget::Session(SessionKey::new(session)?), (*event).to_owned())
            }
            [root, session, window_root, window, event] if *root == "session" && *window_root == "window" => (
                EventTarget::Window {
                    session: SessionKey::new(session)?,
                    window: WindowKey::new(window)?,
                },
                (*event).to_owned(),
            ),
            [root, session, block_root, block, event @ ..]
                if *root == "session" && *block_root == "block" && !event.is_empty() =>
            {
                (
                    EventTarget::Block {
                        session: SessionKey::new(session)?,
                        block: BlockKey::new(block)?,
                    },
                    event.join("."),
                )
            }
            _ => {
                return Err(SubjectError::UnexpectedToken {
                    position: 5,
                    expected: "an adapter, session, window, or block event target",
                    actual: tokens[5..].join("."),
                });
            }
        };

        let event = EventKind::parse_for(target.kind(), &event_name)?;
        Ok(Self { host, target, event })
    }

    pub const fn host(&self) -> &HostAlias {
        &self.host
    }

    pub const fn target(&self) -> &EventTarget {
        &self.target
    }

    pub const fn event(&self) -> EventKind {
        self.event
    }
}

impl fmt::Display for EventSubject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{SUBJECT_PREFIX}.{SUBJECT_VERSION}.{HOST_ROOT}.{}.{EVENTS_ROOT}",
            self.host
        )?;
        match &self.target {
            EventTarget::Adapter => write!(f, ".adapter.{}", self.event),
            EventTarget::Session(session) => write!(f, ".session.{session}.{}", self.event),
            EventTarget::Window { session, window } => {
                write!(f, ".session.{session}.window.{window}.{}", self.event)
            }
            EventTarget::Block { session, block } => {
                write!(f, ".session.{session}.block.{block}.{}", self.event)
            }
        }
    }
}

fn expect(tokens: &[&str], position: usize, expected: &'static str) -> Result<(), SubjectError> {
    let actual = tokens.get(position).copied().unwrap_or("");
    if actual == expected {
        Ok(())
    } else {
        Err(SubjectError::UnexpectedToken {
            position,
            expected,
            actual: actual.to_owned(),
        })
    }
}
