#[tokio::test]
async fn successful_probe_without_restart_cannot_pass_lifecycle() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let mut node = tokio::process::Command::new("/usr/bin/true")
        .kill_on_drop(true)
        .spawn()?;
    let mut restarts = 0;
    let result = super::supervise_restarts(root.path(), &mut node, async |_| -> anyhow::Result<()> {
        restarts += 1;
        anyhow::bail!("no restart request exists")
    })
    .await;
    assert!(result.is_err(), "a successful probe without restart falsely passed");
    assert_eq!(restarts, 0, "a restart callback ran without a request");
    Ok(())
}

#[tokio::test]
async fn successful_probe_after_completed_restart_passes() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    std::fs::write(
        root.path().join("lifecycle-request-1.json"),
        serde_json::to_vec(&serde_json::json!({
            "schema": "native-worker-lifecycle-request-v1", "sequence": 1, "action": "restart", "lease_id": "synthetic-lease"
        }))?,
    )?;
    let mut node = tokio::process::Command::new("/bin/cat")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = node.stdin.take();
    let mut restarts = 0;
    let status = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        super::supervise_restarts(root.path(), &mut node, async |_| {
            restarts += 1;
            drop(input.take());
            Ok(())
        }),
    )
    .await??;
    assert!(status.success());
    assert_eq!(restarts, 1);
    Ok(())
}
