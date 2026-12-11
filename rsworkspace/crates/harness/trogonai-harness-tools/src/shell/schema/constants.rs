/// What the model is told the shell tool is for.
pub const DESCRIPTION: &str = "Run a command with action=run, for tests, builds, and programs that need a process; read, list, search, and change files with the dedicated file tools instead. Output is captured in full, so do not rerun a command to re-capture it; redirect in the same command to save it. A command still running after yield_time_ms returns a session_id for action=interact (observe or send input) and action=stop. Never detach with &, nohup, setsid, or double-forking.";

pub(super) const ACTION_DESCRIPTION: &str = "Send only the fields for the chosen action.";
