//! What the host does with a kernel folder it must not start. No guest runs here.

use std::fs;
use std::time::Duration;

use crate::constants::OTHER_DIGEST;
use crate::support::{Host, TestResult, host};
use trogon_sandbox_wasmkernel_protocol::{ErrorCode, HostMessage};

fn folder() -> TestResult<tempfile::TempDir> {
    let root = tempfile::tempdir()?;
    fs::write(root.path().join("SHA256SUMS"), "")?;
    Ok(root)
}

#[test]
fn a_kernel_set_the_operator_did_not_pin_fails_the_lease() -> TestResult {
    let root = folder()?;
    let mut command = host();
    command
        .arg("--kernels")
        .arg(root.path())
        .args(["--kernels-sha256", OTHER_DIGEST])
        .arg("--cache-dir")
        .arg(root.path().join("cache"))
        .arg("--state-dir")
        .arg(root.path().join("state"));
    let mut host = Host::spawn(command)?;
    let failed = host.next()?.0;
    assert!(
        matches!(&failed, HostMessage::Error { id: None, code: ErrorCode::Other, message } if message.contains(OTHER_DIGEST)),
        "{failed:?}"
    );
    let (status, _) = host.retire(Duration::from_secs(10))?;
    assert!(!status.success());
    Ok(())
}

#[test]
fn the_doctor_reports_a_kernel_set_the_operator_did_not_pin() -> TestResult {
    let root = folder()?;
    let output = host()
        .arg("--doctor")
        .arg("--kernels")
        .arg(root.path())
        .args(["--kernels-sha256", OTHER_DIGEST])
        .arg("--cache-dir")
        .arg(root.path().join("cache"))
        .output()?;
    let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        (&report["backend"], &report["available"]),
        (&"wasmkernel".into(), &false.into())
    );
    assert!(
        report["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains(OTHER_DIGEST)),
        "{report}"
    );
    assert!(!output.status.success());
    Ok(())
}

#[test]
fn limits_outside_what_wasmkernel_takes_are_refused() -> TestResult {
    let root = folder()?;
    for wrong in [
        ["--cpus", "0"],
        ["--cpus", "17"],
        ["--memory-mib", "255"],
        ["--memory-mib", "4097"],
        ["--max-file-bytes", "16777217"],
    ] {
        let output = host()
            .arg("--doctor")
            .arg("--kernels")
            .arg(root.path())
            .args(["--kernels-sha256", OTHER_DIGEST])
            .arg("--cache-dir")
            .arg(root.path())
            .args(wrong)
            .output()?;
        assert_eq!(output.status.code(), Some(2), "{wrong:?}");
    }
    Ok(())
}
