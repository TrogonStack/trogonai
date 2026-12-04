use super::*;
use crate::isolation::limits::{CgroupDelegation, ResourceEnforcer, ResourceLimits};

#[tokio::test]
async fn recovery_requires_the_original_boot_parent_and_cgroup() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path().join("delegation");
    fs::create_dir(&root)?;
    let limits = ResourceEnforcer {
        cgroup: Some(CgroupDelegation {
            leases: root.clone(),
            cpu: false,
        }),
    };
    let guard = limits.prepare(&ResourceLimits::default())?.into_guard();
    let path = guard
        .cgroup_path()
        .ok_or_else(|| anyhow::anyhow!("cgroup is missing"))?;
    let boot = Uuid::new_v4();
    let receipt = CgroupReceipt::capture_on_boot(&guard, &root, boot)?;
    let receipt = CgroupReceipt::decode(&receipt.encode()?)?;

    assert!(receipt.reopen_on_boot(&root, Uuid::new_v4()).is_err());
    assert!(receipt.reopen_on_boot(directory.path(), boot).is_err());
    let renamed = root.join("moved");
    fs::rename(&path, &renamed)?;
    assert!(receipt.reopen_on_boot(&root, boot).is_err());
    fs::create_dir(&path)?;
    assert!(receipt.reopen_on_boot(&root, boot).is_err());
    fs::remove_dir(&path)?;
    fs::rename(&renamed, &path)?;
    let recovered = receipt
        .reopen_on_boot(&root, boot)?
        .ok_or_else(|| anyhow::anyhow!("cgroup did not reopen"))?;
    fs::remove_file(path.join("pids.max"))?;
    recovered.release().await;
    assert!(receipt.reopen_on_boot(&root, boot)?.is_none());
    drop(guard);
    Ok(())
}

#[test]
fn recovery_rejects_noncanonical_names_before_accessing_the_filesystem() -> anyhow::Result<()> {
    let receipt = CgroupReceipt::decode(&SandboxId::new(
        r#"{"boot":"ignored","name":"../../escape","parent":{"device":0,"inode":0},"directory":{"device":0,"inode":0}}"#,
    )?)?;
    let wrong = receipt.reopen_on_boot(Path::new("/no-delegation"), Uuid::new_v4());
    assert_eq!(
        wrong
            .err()
            .ok_or_else(|| anyhow::anyhow!("invalid name was accepted"))?
            .kind(),
        io::ErrorKind::InvalidData
    );
    Ok(())
}
