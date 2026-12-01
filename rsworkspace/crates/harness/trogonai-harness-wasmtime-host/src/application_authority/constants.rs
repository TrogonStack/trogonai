//! Constants for the `application_authority` module.

use std::time::Duration;

pub(super) const MAX_CALLS: usize = 256;

pub(super) const CALL_LIFETIME: Duration = Duration::from_secs(300);
