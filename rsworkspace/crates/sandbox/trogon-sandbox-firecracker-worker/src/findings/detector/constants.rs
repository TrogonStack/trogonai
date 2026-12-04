use std::time::Duration;

/// How often lease signals are read. A scrape of three leases with hardware counters took
/// about 1 ms on the #1618 lab host, so this costs about 0.02% of one core.
pub(super) const SAMPLE_INTERVAL: Duration = Duration::from_secs(5);
