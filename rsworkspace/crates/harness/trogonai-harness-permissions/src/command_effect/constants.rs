pub(super) const MAX_COMMAND_BYTES: usize = 8 * 1024;

pub(super) const MAX_LS_OPERANDS: usize = 64;

pub(super) const MAX_GIT_PATHSPECS: usize = 64;

pub(super) const MAX_LINE_COUNT: usize = 10_000;

pub(super) const MAX_GIT_LOG_COUNT: usize = 1_000;

/// What direct read-only git adds after the runtime's own prelude.
///
/// Read-only inspection never needs a transport, and a partial clone fetches
/// missing objects on demand through whichever one its config names. The
/// environment asks git not to, but a git that predates `GIT_NO_LAZY_FETCH`
/// ignores that; this setting reaches the fetch git starts for itself and
/// closes every transport whatever the version.
pub(super) const DIRECT_GIT_TRANSPORTS_OFF: &[&str] = &["-c", "protocol.allow=never"];

/// How many pipeline stages a direct plan may describe.
pub const MAX_DIRECT_PIPELINE_STAGES: usize = 8;
