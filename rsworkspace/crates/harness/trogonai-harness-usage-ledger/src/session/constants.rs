//! Fixed numbers and names this part of the ledger is built around.

use std::time::Duration;

/// What a trace line from a session module is filed under.
pub(crate) const TRACE_SCOPE: &str = "session";

/// How many times a round of lookups is repeated before the session gives up.
pub const MAX_ATTEMPTS: usize = 30;

/// How long a round waits before asking again.
pub const RETRY_WAIT: Duration = Duration::from_secs(1);

/// How long the wait goes between checks for a caller that gave up.
pub(crate) const RETRY_SLICE: Duration = Duration::from_millis(5);

/// How much time a host gives the current round before cancelling it at exit.
///
/// A one-shot host has to persist what a prompt produced without turning exit
/// into an API wait, so the round gets a drain and not a join.
pub const SHUTDOWN_BUDGET: Duration = Duration::from_millis(250);

/// How many invocations may be in flight at once.
///
/// A ceiling rather than a growable list, because a runtime that has somehow started
/// sixty-five gateway calls without finishing any of them has lost track of its
/// own turns, and the ledger would rather say so than keep counting.
pub const MAX_ACTIVE_INVOCATIONS: usize = 64;

/// What the sidecar is called inside a session's directory.
pub const SIDECAR_FILE: &str = "usage-v2.json";

/// The most a sidecar may weigh.
///
/// The snapshot's own ceiling plus room for the envelope around it, so a
/// snapshot that is exactly as large as it may be still fits in a sidecar.
pub const MAX_SIDECAR_BYTES: usize = MAX_SNAPSHOT_BYTES + 512;

pub(crate) const MAX_MODELS: usize = 32;

pub(crate) const MAX_PENDING_GENERATIONS: usize = 16;

pub(crate) const MAX_PUBLICATION_BACKLOG: usize = 16;

pub(crate) const MAX_USAGE_INCIDENTS: usize = 16;

pub(crate) const MAX_IDENTIFIER_BYTES: usize = 8 * 1024;

pub(crate) const MAX_ORIGIN_BYTES: usize = 2048;

pub(crate) const MAX_TEAM_BYTES: usize = 255;

/// The ceiling on a persisted snapshot, in bytes.
pub const MAX_SNAPSHOT_BYTES: usize = 256 * 1024;

/// The number of fields the rollback-readable shape has, exactly.
pub(crate) const ROLLBACK_FIELDS: usize = 18;

/// The number of fields the current shape has, exactly.
pub(crate) const RICH_FIELDS: usize = 23;
