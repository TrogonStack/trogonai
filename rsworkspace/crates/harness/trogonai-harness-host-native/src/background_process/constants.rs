use std::time::Duration;

/// The scope background tracing is recorded under.
pub(super) const TRACE_SCOPE: &str = "background";

/// The byte the wrapper reads before it will run anything.
pub(super) const RELEASE_BYTE: u8 = 0x06;

/// The byte the wrapper writes to say it is up and waiting.
pub(super) const READY_BYTE: u8 = b'R';

/// The shell the wrapper is written in, blocked on its own standard input.
///
/// `printf` announces the wrapper; the read that follows is what blocks it. The
/// command text arrives after the release byte and is captured with a trailing
/// period that is then stripped, because a command substitution eats trailing
/// newlines and a command must run as it was written.
pub(super) const WRAPPER: &str = concat!(
    "printf 'R' >&2\n",
    "release=\n",
    "IFS= read -r release || exit 125\n",
    "expected=$(printf '\\006')\n",
    "[ \"$release\" = \"$expected\" ] || exit 125\n",
    "script=$(command cat; command printf .)\n",
    "script=${script%.}\n",
    "exec 0</dev/null\n",
    "exec 2>&1\n",
    "trap '' HUP\n",
    "eval \"$script\"\n",
    "status=$?\n",
    "printf '\\n__TROGONAI_EXIT_CODE__=%s\\n' \"$status\"\n",
    "exit \"$status\"",
);

/// How long a wrapper that never came up is given to go away.
pub(super) const FAILED_HANDSHAKE_CLEANUP: Duration = Duration::from_millis(2000);

/// How often a process being waited on is looked at again.
pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// How long a signalled process tree is given before it is killed outright.
pub(super) const TERMINATION_GRACE: Duration = Duration::from_millis(250);

/// How often a signalled process tree is looked at again.
pub(super) const TREE_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// The most of `ps` output that is read looking for a process tree.
pub(super) const PROCESS_TABLE_LIMIT: usize = 1024 * 1024;
