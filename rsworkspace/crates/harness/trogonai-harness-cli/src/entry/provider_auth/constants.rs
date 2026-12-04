//! Constants for the `entry::provider_auth` module.

use std::time::Duration;

pub(super) const AUTH_MODE_VARIABLE: &str = "TROGONAI_AGENT_AUTH_MODE";

pub(super) const GATEWAY_CATALOG_REFRESH: Duration = Duration::from_secs(5 * 60);
