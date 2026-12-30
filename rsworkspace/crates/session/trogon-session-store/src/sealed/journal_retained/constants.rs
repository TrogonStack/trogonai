use std::time::Duration;

/// Exact JetStream store for sealed primary completion commands.
pub const PROVIDER_PRIMARY_COMPLETIONS_STREAM: &str = "PROVIDER_PRIMARY_COMPLETIONS";

/// Exact JetStream store for sealed sender recovery records.
pub const PROVIDER_SENDER_RECOVERIES_STREAM: &str = "PROVIDER_SENDER_RECOVERIES";

/// Subject filter suffix for primary completion journals (after the tenant account).
pub const PROVIDER_PRIMARY_COMPLETION_FILTER_SUFFIX: &str = ".model_access.v1.primary_completion.*.*";

/// Subject filter suffix for sender recovery journals (after the tenant account).
pub const PROVIDER_SENDER_RECOVERY_FILTER_SUFFIX: &str = ".model_access.v1.sender_recovery.*.*";

pub(super) const READ_TIMEOUT: Duration = Duration::from_secs(5);
