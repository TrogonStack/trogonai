/// The error codes a provider sends with a 429 that no wait will clear: the
/// account is out of credit or over a spend cap, not busy.
///
/// OpenAI documents its codes on its error-codes page; a plain rate or
/// concurrency limit there is `rate_limit_exceeded` and stays retryable.
/// Anthropic sends every 429 as `rate_limit_error` and marks a spend cap only
/// with `error.details.error_code` (`enforced_spend_limit_reached`).
pub(super) const QUOTA_EXHAUSTED_CODES: &[&str] = &[
    "insufficient_quota",
    "credit_balance_exhausted",
    "organization_spend_limit_exceeded",
    "project_spend_limit_exceeded",
    "api_key_spend_limit_exceeded",
    "organization_usage_limit_exceeded",
    "enforced_spend_limit_reached",
];
