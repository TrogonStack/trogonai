#[test]
fn custody_publication_collision_leaves_no_pending_file() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let original = serde_json::json!({"generation":1});
    super::publish_custody_at(root.path(), "record.json", &original)?;
    assert!(super::publish_custody_at(root.path(), "record.json", &serde_json::json!({"generation":2})).is_err());
    assert_eq!(std::fs::read_dir(root.path())?.count(), 1);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&std::fs::read(root.path().join("record.json"))?)?,
        original
    );
    Ok(())
}

#[test]
fn darwin_cold_probe_requires_mount_readiness_without_host_mounts() {
    assert!(super::readiness_custody_required(
        std::path::Path::new("/tmp/acceptance/darwin-cold.mjs"),
        false
    ));
    assert!(super::readiness_custody_required(
        std::path::Path::new("darwin-cold.mjs"),
        false
    ));
    assert!(!super::readiness_custody_required(
        std::path::Path::new("/tmp/acceptance/darwin-worker.mjs"),
        false
    ));
    assert!(!super::readiness_custody_required(
        std::path::Path::new("darwin-preview.mjs"),
        false
    ));
    assert!(super::readiness_custody_required(
        std::path::Path::new("darwin-worker.mjs"),
        true
    ));
    assert!(super::readiness_custody_required(
        std::path::Path::new("darwin-cold.mjs"),
        true
    ));
}

#[test]
fn cold_readiness_requires_exact_capacity_three_while_host_mounts_keep_positive_capacity() {
    assert!(super::ensure_mount_readiness_capacity(0, 3, true).is_ok());
    assert!(super::ensure_mount_readiness_capacity(0, 2, true).is_err());
    assert!(super::ensure_mount_readiness_capacity(0, 4, true).is_err());
    assert!(super::ensure_mount_readiness_capacity(1, 3, true).is_err());
    assert!(super::ensure_mount_readiness_capacity(0, 1, false).is_ok());
    assert!(super::ensure_mount_readiness_capacity(0, 3, false).is_ok());
    assert!(super::ensure_mount_readiness_capacity(0, 0, false).is_err());
    assert!(super::ensure_mount_readiness_capacity(1, 1, false).is_err());
}

#[test]
fn mount_readiness_custody_record_matches_cold_probe_assertions() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let worker = trogon_sandbox_contract::WorkerId::new("transport-worker")?;
    super::ensure_mount_readiness_capacity(0, 3, true)?;
    super::publish_custody_at(
        root.path(),
        "mount-readiness.json",
        &serde_json::json!({
            "schema":"native-public-mount-readiness-v1", "harness_pid":std::process::id(),
            "worker_id":worker, "current_leases":0, "max_concurrent_leases":3,
            "emitted_at":{"secs_since_epoch":1_700_000_000,"nanos_since_epoch":0}
        }),
    )?;
    let readiness: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.path().join("mount-readiness.json"))?)?;
    assert_eq!(readiness["schema"], "native-public-mount-readiness-v1");
    assert_eq!(readiness["harness_pid"], std::process::id());
    assert_eq!(readiness["worker_id"], "transport-worker");
    assert_eq!(readiness["current_leases"], 0);
    assert_eq!(readiness["max_concurrent_leases"], 3);
    Ok(())
}
