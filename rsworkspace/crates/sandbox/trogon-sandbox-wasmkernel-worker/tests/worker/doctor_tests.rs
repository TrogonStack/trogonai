//! The worker's `doctor`, without a guest.

use std::process::Command;

use serde_json::Value;

use crate::host_program::fake;
use crate::support::TestResult;

fn doctor() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-sandbox-wasmkernel-worker"));
    command.env_clear().args(["doctor", "--json"]);
    command
}

fn status(stdout: &[u8]) -> TestResult<String> {
    let report: Value = serde_json::from_slice(stdout)?;
    let status = report.pointer("/checks/0/status").and_then(Value::as_str);
    Ok(status.ok_or("no check")?.to_owned())
}

#[test]
fn the_doctor_asks_the_host() -> TestResult {
    let folder = tempfile::tempdir()?;
    for (behavior, expected) in [("", "pass"), ("unavailable", "fail"), ("other-size", "fail")] {
        let output = doctor().args(fake(folder.path(), behavior)?).output()?;
        assert_eq!(status(&output.stdout)?, expected, "{behavior}");
        assert_eq!(output.status.success(), expected == "pass", "{behavior}");
    }
    Ok(())
}

#[test]
fn the_doctor_names_the_options_it_needs() -> TestResult {
    let output = doctor().output()?;
    assert_eq!(status(&output.stdout)?, "fail");
    let report = String::from_utf8(output.stdout)?;
    assert!(
        report.contains("--kernels-sha256") && !output.status.success(),
        "{report}"
    );
    Ok(())
}
