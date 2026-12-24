use std::time::Duration;

/// The longest a capsule may live, matching the ADR#0094 operational default
/// for the attempt, state and capsule lifetime.
pub const CAPSULE_MAX_LIFETIME: Duration = Duration::from_secs(600);

/// The subject the connections service calls to open a capsule.
pub const CAPSULE_OPEN_SUBSCRIPTION: &str = "*.secrets.v1.service.*.SecretExchangeService.OpenTransactionCapsule";

/// The subject the broker calls to consume a capsule.
pub const CAPSULE_CONSUME_SUBSCRIPTION: &str = "*.secrets.v1.service.*.SecretExchangeService.ConsumeTransactionCapsule";

/// How many random capsule references `open` tries before it gives up. A
/// collision is a 2^-256 event; the bound exists so a broken store cannot
/// spin forever.
pub(crate) const CAPSULE_REF_ATTEMPTS: usize = 4;
