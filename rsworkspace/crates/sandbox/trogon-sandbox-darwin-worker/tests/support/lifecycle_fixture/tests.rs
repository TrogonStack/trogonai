#[tokio::test]
async fn successful_probe_without_restart_cannot_pass_lifecycle() {
    let root = tempfile::tempdir().unwrap();
    let mut node = tokio::process::Command::new("/usr/bin/true")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let result = super::supervise_restarts(root.path(), &mut node, async |_| -> anyhow::Result<()> {
        panic!("no restart request exists")
    })
    .await;
    assert!(result.is_err(), "a successful probe without restart falsely passed");
}

#[tokio::test]
async fn successful_probe_after_completed_restart_passes() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("lifecycle-request-1.json"), serde_json::to_vec(&serde_json::json!({
        "schema": "native-worker-lifecycle-request-v1", "sequence": 1, "action": "restart", "lease_id": "synthetic-lease"
    })).unwrap()).unwrap();
    let mut node = tokio::process::Command::new("/bin/cat")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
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
    .await
    .unwrap()
    .unwrap();
    assert!(status.success());
    assert_eq!(restarts, 1);
}
