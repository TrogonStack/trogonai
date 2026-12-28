use anyhow::Result;
use serde_json::Value;
use std::io::Write;

pub(super) fn report(result: Result<Value>, drain: Result<()>, mut output: impl Write) -> Result<()> {
    // The server may already have committed a claim or a post. A local
    // cleanup failure must never invite a retry or hide the attempted ID.
    if drain.is_err() {
        let _ = writeln!(std::io::stderr().lock(), "warning: Team broker cleanup failed");
    }
    writeln!(output, "{}", result?)?;
    Ok(())
}

#[cfg(test)]
#[path = "report_tests.rs"]
mod tests;
