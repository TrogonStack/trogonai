//! Bounded budgets and fixed operator summaries for the journal check.

use std::time::Duration;

/// Upper bound covering nine TLS dials and three monitored holder startups.
pub(super) const STARTUP_TIMEOUT: Duration = Duration::from_secs(90);

/// Fixed success line. Printed only after `connections().run` returns `Some(())`.
pub(super) const READY_SUMMARY: &[u8] = b"{\"journals\":\"ready\"}\n";
