/// Longest search text a row repeats, after terminal-safe encoding.
pub(super) const MAX_QUERY_LABEL_BYTES: usize = 60;

pub(super) const REPLAY_PREFIXES: [&str; 2] = ["trogonai-command-replay-", "trogonai-managed-replay-"];
