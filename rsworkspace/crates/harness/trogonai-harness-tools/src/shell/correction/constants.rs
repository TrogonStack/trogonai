pub(super) const MAX_FEEDBACK_BYTES: usize = 16 * 1024;

pub(super) const MAX_OBJECT_FIELDS: usize = 32;

pub(super) const RETRY_INSTRUCTION: &str = "Call shell once using retry_with exactly.";

pub(super) const SESSION_RETRY_INSTRUCTION: &str = "Call shell_session once using retry_with exactly.";

pub(super) const SESSION_FIELDS_PROBLEM: &str = "shell takes no tty, chars, keys, shell, reload or profile; call shell_session with the same arguments for interactive programs and startup-file control.";
