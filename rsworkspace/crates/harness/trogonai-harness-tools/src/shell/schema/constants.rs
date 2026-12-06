/// What the model is told the shell tool is for.
pub const DESCRIPTION: &str = "Run a command with action=run, for tests, builds, and programs that need a process; read, list, search, and change files with the dedicated file tools instead. Output is captured in full and is terminal-safe, so do not rerun a command to check or re-capture it; to save output to a file, redirect it in the same command. A command still running after yield_time_ms returns a session_id: use action=interact to observe it or send input, and action=stop to end it. Never detach with &, nohup, setsid, or double-forking.";

pub(super) const ACTION_DESCRIPTION: &str = "run starts command; interact observes session_id or sends it input; stop ends session_id. Send only the fields for the chosen action.";
