use crate::watcher_error::WatcherError;
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum BoardError {
    #[error("authorization change {0} is pending until active transfers have a durable decision")]
    AuthorizationChangePending(u64),
    #[error(transparent)]
    Watcher(#[from] WatcherError),
    #[error(
        "invalid channel path: expected `/`-separated names, each non-empty with no `*`, control characters or \
         surrounding spaces and never `.` or `..`, such as `agents` or `team/backend`. GetBoard lists \
         a board's channels, and ListTasks with channel `*` shows tasks in all of them"
    )]
    InvalidChannel,
    #[error("board, principal, group, or grant name is empty")]
    EmptyName,
    #[error("board already exists")]
    BoardExists,
    #[error("board does not exist")]
    BoardMissing,
    #[error("invalid proposed authorization change")]
    InvalidAuthorizationChange,
    #[error("authorization change id exhausted")]
    AuthorizationChangeIdExhausted,
    #[error("channel already exists")]
    ChannelExists,
    #[error("grant id already exists")]
    GrantExists,
    #[error("grant id does not exist")]
    GrantMissing,
    #[error("invalid connector sync key")]
    InvalidConnectorSyncKey,
    #[error("connector sync channel does not exist")]
    ConnectorSyncChannelMissing,
    #[error("connector sync key already belongs to another workload in this channel")]
    ConnectorSyncConflict,
    #[error("connector source requires a matching channel sync opt-in")]
    ConnectorSourceOptInMissing,
    #[error("connector source already belongs to a different native channel")]
    ConnectorSourceConflict,
}
