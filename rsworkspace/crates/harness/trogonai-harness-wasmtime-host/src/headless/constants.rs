//! Constants for the `headless` module.

use std::time::Duration;

/// How long a cancelled turn has to report how it ended before the host
/// stops waiting for it.
pub(super) const CANCEL_GRACE: Duration = Duration::from_secs(5);

/// The request id the run's one prompt carries.
pub(super) const PROMPT_REQUEST: &str = "headless-prompt";
