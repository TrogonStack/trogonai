use std::time::Duration;

pub(super) const TRACE_SCOPE: &str = "core";

/// How much of a stream is read before it is reported.
pub(super) const READ_CHUNK_BYTES: usize = 4096;

/// How long one wait for the ready byte may sleep before looking again.
pub(super) const READY_POLL: Duration = Duration::from_millis(50);

/// A shell wrapper that speaks the supervisor handshake on standard error and
/// standard input, then runs whatever script the parent writes after the
/// release byte. Used only in this crate's tests, because the test binary is
/// not trogonai itself and cannot be asked to be a supervisor.
#[cfg(test)]
pub(super) const SUPERVISOR_WRAPPER: &str = concat!(
    "printf '\\036' >&2\n",
    "release=$(dd bs=1 count=1 2>/dev/null) || exit 125\n",
    "expected=$(printf '\\006')\n",
    "[ \"$release\" = \"$expected\" ] || exit 125\n",
    "script=$(command cat; command printf .)\n",
    "script=${script%.}\n",
    "exec 0</dev/null\n",
    "exec 2>&1\n",
    "eval \"$script\"\n",
);
