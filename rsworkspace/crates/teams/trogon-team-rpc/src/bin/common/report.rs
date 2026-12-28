use anyhow::Result;
use serde_json::Value;
use std::io::Write;

pub(super) fn report(result: Result<Value>, drain: Result<()>, mut output: impl Write) -> Result<()> {
    drain?;
    writeln!(output, "{}", result?)?;
    Ok(())
}
