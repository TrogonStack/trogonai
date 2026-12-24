/// The error codes that say the account is out of credit or over a spend cap,
/// not busy: no wait will clear them.
///
/// OpenAI documents its codes on its error-codes page; a plain rate or
/// concurrency limit there is `rate_limit_exceeded` (or `slow_down`) and stays
/// retryable. Anthropic sends a spend cap as a 429 `rate_limit_error` and marks
/// it only with `error.details.error_code`; its `ramp_limit_exceeded` detail is
/// a rate limit and stays retryable. Anthropic's 402 `billing_error` is a
/// billing or payment problem on the account.
pub(super) const QUOTA_EXHAUSTED_CODES: &[&str] = &[
    "insufficient_quota",
    "credit_balance_exhausted",
    "organization_spend_limit_exceeded",
    "project_spend_limit_exceeded",
    "api_key_spend_limit_exceeded",
    "organization_usage_limit_exceeded",
    "billing_error",
    "enforced_spend_limit_reached",
    "contract_spend_limit_reached",
    "linked_organization_spend_limit_reached",
];
