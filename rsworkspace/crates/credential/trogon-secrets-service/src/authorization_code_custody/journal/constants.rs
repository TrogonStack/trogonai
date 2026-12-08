use std::time::Duration;

/// The operator-managed bucket holding exchange claims. It is never created by
/// the service.
pub const EXCHANGE_JOURNAL_BUCKET: &str = "SECRETS_AUTHORIZATION_CODE_EXCHANGES";

/// The shortest bucket `max_age` accepted. Attempts live ten minutes; an hour
/// leaves room for reconciliation and operator inspection.
pub const EXCHANGE_JOURNAL_MIN_MAX_AGE: Duration = Duration::from_secs(3600);

pub(super) const SETTLE_ATTEMPTS: usize = 4;
