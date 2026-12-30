/// Exact ids only. Empty, control, and NATS wildcard tokens are refused.
pub(crate) fn exact_id(value: &str) -> bool {
    value.len() <= 128
        && !value.is_empty()
        && value.trim() == value
        && !value.contains(['*', '>'])
        && !value.chars().any(char::is_control)
}
