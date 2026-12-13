/// What the model is told the shell tool is for.
pub const DESCRIPTION: &str = "Run a command with action=run, for tests, builds, and programs that need a process; read, list, search, and change files with the dedicated file tools instead. Output is captured in full, so do not rerun a command to re-capture it; redirect in the same command to save it. A command still running after yield_time_ms returns a session_id for action=interact (observe) and action=stop. For programs that need a TTY or typed input, use shell_session. Never detach with &, nohup, setsid, or double-forking.";

/// What the model is told the shell_session tool is for.
pub const SESSION_DESCRIPTION: &str = "shell with interactive fields: run with tty=true for programs that need a terminal, then interact with chars to type into them; profile, shell and reload choose a run's startup files and shell. Sessions are shared with shell. Use shell for everything else. Never detach with &, nohup, setsid, or double-forking.";

pub(super) const ACTION_DESCRIPTION: &str = "Send only the fields for the chosen action.";
