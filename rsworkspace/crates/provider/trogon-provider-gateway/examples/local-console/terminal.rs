//! The one way this command-line example writes to the terminal. No tracing
//! subscriber exists before telemetry starts, or when the host is not composed.
use std::{fmt::Display, io::Write};

/// Says on standard output that the host is serving.
pub(super) fn announce(line: impl Display) {
    writeln!(std::io::stdout().lock(), "{line}").expect("failed printing to stdout");
}

/// Reports a failure on standard error.
pub(super) fn error(line: impl Display) {
    writeln!(std::io::stderr().lock(), "{line}").expect("failed printing to stderr");
}
