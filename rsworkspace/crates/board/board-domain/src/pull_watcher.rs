//! Pull journal of one watcher owner on one board: its registration, the
//! checkpoint of scanned board events, leased matches, and the sync inbox.

use thiserror::Error;

mod command;
mod constants;
mod legacy;
mod proto;
mod state;
#[cfg(test)]
mod tests;
mod values;

pub use command::{PullWatcherAction, PullWatcherCommand, RegisterWatcher};
pub use legacy::LegacyEntry;
pub use state::PullWatcherState;
pub use trogonai_proto::board::pull_watchers::v1;
pub use values::{
    InboxChange, InboxEvent, Lease, MatchChange, MatchSource, Pending, PendingInbox, Registration, SyncRegistration,
    VercelWakeTarget, WatchDefinitions,
};

pub type PullWatcherEvent = v1::PullWatcherEvent;

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum PullWatcherEvolveError {
    #[error("pull watcher event field {0} is invalid")]
    Invalid(&'static str),
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum PullWatcherDecideError {
    #[error("watcher registration is missing")]
    NoRegistration,
    #[error("match is missing")]
    NoMatch,
    #[error("the match belongs to another lease")]
    StaleLease,
    #[error("the watcher checkpoint moved since it was read")]
    Stale,
    #[error("invalid watcher checkpoint advance")]
    InvalidAdvance,
    #[error("watcher wake is not due")]
    NotDue,
    #[error("watcher registration is unchanged")]
    Unchanged(Box<Registration>),
    #[error("the command changes nothing")]
    NoChanges,
}
