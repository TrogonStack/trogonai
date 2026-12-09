use std::time::Duration;

/// The protected subject the connections service publishes to.
pub const EXCHANGE_AUTHORIZATION_CODE_SUBSCRIPTION: &str =
    "*.secrets.v1.service.*.SecretExchangeService.ExchangeAuthorizationCode";

/// How long one exchange call may run before the caller sees an unknown
/// outcome. The provider effect's own timeout is shorter; this only bounds
/// queueing and staging.
pub const EXCHANGE_DEADLINE: Duration = Duration::from_secs(30);
