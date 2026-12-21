use std::fs;
use std::os::unix::fs::PermissionsExt;

use serde_json::json;
use tempfile::TempDir;
use trogon_sandbox_contract::{CommandOutput, RunCommandRequest};

use super::{Vx, VxError};

pub(super) fn fake(script: &str) -> anyhow::Result<(TempDir, Vx)> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("vx");
    fs::write(&path, format!("#!/bin/sh\nset -eu\n{script}\n"))?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    Ok((dir, Vx::new(path, "https://api.example.com".into(), "fixture".into())?))
}

fn request() -> anyhow::Result<RunCommandRequest> {
    Ok(serde_json::from_value(json!({
        "lease_id": "test", "command": ["printf", "--help", "$(exit 7)"],
        "timeout_seconds": 2, "max_output_bytes": 4
    }))?)
}

#[test]
fn refuses_insecure_or_ambiguous_endpoints() {
    for api in [
        "cluster",
        "http://example.com",
        "https://example.com/path",
        "https://127.0.0.1",
        "https://name@cluster",
        "https://example.com:443",
    ] {
        assert!(Vx::new("/bin/sh".into(), api.into(), "fixture".into()).is_err());
    }
}

#[tokio::test]
async fn exec_preserves_argv_and_distinguishes_guest_125_from_vx_failure() -> anyhow::Result<()> {
    let (_dir, vx) = fake(
        r#"
test "$1 $2 $3 $4 $5 $6 $7 $8" = "machine exec mch_f --json --no-terminal --timeout 2s --"
test "$9" = printf && test "${10}" = --help && test "${11}" = '$(exit 7)'
test -n "$VIRTAX_API_KEY" && test -z "${HOME+x}"
echo '{"output":"YWJjZGVm"}'
echo '{"errors":"AP8="}'
echo '{"exited":{"code":125}}'
exit 125"#,
    )?;
    let output = vx.exec("mch_f", &request()?).await?;
    assert_eq!(output.exit_code, 125);
    assert_eq!(output.stderr, [0, 255]);
    assert!(output.truncated.is_truncated());
    assert!(output.stdout.starts_with(b"ab") && output.stdout.ends_with(b"ef"));
    Ok(())
}

#[tokio::test]
async fn exec_requires_a_consistent_exit_receipt() -> anyhow::Result<()> {
    for script in [
        "exit 125",
        "echo '{\"exited\":{\"code\":1}}'",
        "echo '{\"output\":\"?\"}'",
        "echo '{\"exited\":{\"code\":0}}'; echo '{}'",
    ] {
        let (_dir, vx) = fake(script)?;
        assert!(matches!(vx.exec("mch_1", &request()?).await, Err(VxError::Unconfirmed)));
    }
    Ok(())
}

#[tokio::test]
async fn exec_deadline_keeps_partial_output() -> anyhow::Result<()> {
    let (_dir, vx) = fake("echo '{\"output\":\"aGk=\"}'; exec /bin/sleep 10")?;
    let mut req = request()?;
    req.timeout_seconds = 1;
    let output = vx.exec("mch_1", &req).await?;
    assert!(output.timed_out.is_timed_out());
    assert_eq!(output.exit_code, CommandOutput::TIMED_OUT_EXIT_CODE);
    assert_eq!(output.stdout, b"hi");
    Ok(())
}

#[tokio::test]
async fn only_a_confirmed_refusal_releases_create_capacity() -> anyhow::Result<()> {
    for (script, refused) in [
        ("exit 5", true),
        ("exit 7", false),
        ("echo '{\"id\":\"mch_1\"}'", false),
        ("echo '{\"id\":\"dsk_1 --all\"}'", false),
    ] {
        let (_dir, vx) = fake(script)?;
        let result = vx
            .create_disk("registry.example.com/agent:1", "test", &Default::default())
            .await;
        assert!(result.is_err_and(|e| e.definitely_refused_create() == refused));
    }
    Ok(())
}

#[tokio::test]
async fn retries_confirm_removal_and_reject_wrong_resource_types() -> anyhow::Result<()> {
    let (_dir, vx) = fake(
        r#"
case "$1 $2" in
    "machine stop") exit 4 ;;
    "machine remove") exit 3 ;;
    "disk remove") exit 6 ;;
esac"#,
    )?;
    vx.remove_machine("mch_1").await?;
    assert!(matches!(vx.remove_machine("dsk_1").await, Err(VxError::Unconfirmed)));
    assert!(matches!(vx.remove_disk("dsk_1").await, Err(VxError::Failed(6))));
    Ok(())
}
