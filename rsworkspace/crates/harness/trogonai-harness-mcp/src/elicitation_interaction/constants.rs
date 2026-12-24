/// The answer that records consent, or a filled-in form.
pub(super) const ACCEPT_RESPONSE: &str = r#"{"action":"accept"}"#;

/// The answer that refuses this question but not the operation.
pub(super) const DECLINE_RESPONSE: &str = r#"{"action":"decline"}"#;

/// The answer that withdraws from the whole operation.
pub(super) const CANCEL_RESPONSE: &str = r#"{"action":"cancel"}"#;

/// What is shown where a field was left unanswered.
pub(super) const SKIPPED_VALUE: &str = "(skipped)";

/// How many bytes an escape can turn one source byte into, at the very worst.
pub(super) const WORST_CASE_ESCAPE_GROWTH: usize = 12;

/// How many times the browser may be retried before the flow gives up.
pub(super) const BROWSER_RETRIES: usize = 3;
