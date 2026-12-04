pub(super) const TRACE_SCOPE: &str = "core";

/// What every file holding one command's output is named after.
pub const ARTIFACT_FILE_PREFIX: &str = "trogonai-command-";

/// The directory made under the temporary root when nowhere better was given.
pub const ARTIFACT_FALLBACK_DIR_NAME: &str = "trogonai-command-output";

/// What the file holding both streams together is named after.
pub const ARTIFACT_LOG_SUFFIX: &str = ".log";

/// What the file holding standard output alone is named after.
pub const ARTIFACT_STDOUT_SUFFIX: &str = ".stdout.log";

/// What the file holding standard error alone is named after.
pub const ARTIFACT_STDERR_SUFFIX: &str = ".stderr.log";
