//! The limits a decider is asked under, as the daemon reads them from the
//! environment.

use std::str::FromStr;
use std::time::Duration;

use trogon_sandbox_egress_proxy::decider::DeciderLimits;

/// The limits set by `timeout_var` (milliseconds) and `in_flight_var`, or
/// `None` when `timeout_var` is unset. Both must be positive; the in-flight
/// cap defaults to [`DeciderLimits::default`]'s.
pub(super) fn decider_limits(
    get_env: &impl Fn(&str) -> Option<String>,
    timeout_var: &str,
    in_flight_var: &str,
) -> Result<Option<DeciderLimits>, String> {
    let Some(timeout_ms) = number::<u64>(get_env, timeout_var)? else {
        return Ok(None);
    };
    if timeout_ms == 0 {
        return Err(format!("{timeout_var} must be a positive number of milliseconds"));
    }
    let max_in_flight = match number::<usize>(get_env, in_flight_var)? {
        None => DeciderLimits::default().max_in_flight,
        Some(0) => return Err(format!("{in_flight_var} must be a positive number")),
        Some(cap) => cap,
    };
    Ok(Some(DeciderLimits {
        timeout: Duration::from_millis(timeout_ms),
        max_in_flight,
    }))
}

/// The whole number `name` holds, or `None` when it is unset.
pub(super) fn number<T: FromStr>(get_env: &impl Fn(&str) -> Option<String>, name: &str) -> Result<Option<T>, String> {
    get_env(name)
        .map(|raw| raw.parse::<T>().map_err(|_| format!("{name} must be a whole number")))
        .transpose()
}
