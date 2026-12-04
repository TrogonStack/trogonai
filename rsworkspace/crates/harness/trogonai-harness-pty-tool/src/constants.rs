pub(crate) const NAME: &str = "terminal_run";
pub(crate) const DESCRIPTION: &str = "Run a command on a pseudo-terminal in the host workspace and return its output";
pub(crate) const SCHEMA: &str = concat!(
    r#"{"type":"object","properties":{"#,
    r#""command":{"type":"string"},"#,
    r#""input":{"type":"string"},"#,
    r#""timeoutMs":{"type":"integer","minimum":1,"maximum":4294967295}"#,
    r#"},"required":["command"],"additionalProperties":false}"#
);
pub(crate) const DEFAULT_TIMEOUT_MILLIS: u64 = 30_000;
pub(crate) const COLUMNS: u16 = 120;
pub(crate) const ROWS: u16 = 40;
pub(crate) const RESULT_NOTICE: &str = "\n[terminal output truncated: result budget]";
