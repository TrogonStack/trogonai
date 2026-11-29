use std::time::Duration;

/// The directory temporary work goes under when the environment names none.
pub(crate) const FALLBACK_TEMP_BASE: &str = "/tmp";

/// The variable naming where temporary work goes.
pub(crate) const TEMP_BASE_ENV: &str = "TMPDIR";

pub(crate) const BINARY_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
