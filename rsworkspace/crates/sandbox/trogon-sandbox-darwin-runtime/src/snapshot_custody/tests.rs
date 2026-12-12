use super::*;

#[test]
fn custody_limits_are_durable_and_each_tenant_keeps_its_own_allowance() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path())?;
    let disk = dir.path().join("source");
    std::fs::write(&disk, b"four")?;
    std::fs::set_permissions(&disk, std::fs::Permissions::from_mode(0o400))?;
    let worker = WorkerId::new("native-a")?;
    let tenant = TenantId::new("first")?;
    let other = TenantId::new("second")?;
    let capture = |owner: &TenantId, name| Capture::new(owner, &worker, &LeaseId::new("parent"), name, "boot".into());
    let quota: ColdDiskSnapshots =
        serde_json::from_value(serde_json::json!({"max_snapshots_per_tenant":1,"max_bytes_per_tenant":8}))?;
    let first = capture(&tenant, "first")?;
    let receipt = store.publish(first.clone(), &disk, quota)?;
    assert_eq!(store.publish(first, &disk, quota)?, receipt);
    let reopened = Store::new(dir.path())?;
    let second = capture(&tenant, "second")?;
    assert!(reopened.publish(second.clone(), &disk, quota).is_err());
    let bytes_only = serde_json::from_value(serde_json::json!({"max_bytes_per_tenant":7}))?;
    assert!(reopened.publish(second.clone(), &disk, bytes_only).is_err());
    reopened.publish(capture(&other, "first")?, &disk, quota)?;
    assert!(reopened.delete(&tenant, &worker, &receipt.reference)?);
    reopened.publish(second, &disk, quota)?;
    Ok(())
}

#[test]
fn expiry_reaps_the_receipt_and_disk_and_keeps_unexpired_captures() -> Result<()> {
    let state = tempfile::tempdir()?;
    let store = Store::new(state.path())?;
    let disk = state.path().join("source");
    std::fs::write(&disk, b"image")?;
    std::fs::set_permissions(&disk, std::fs::Permissions::from_mode(0o400))?;
    let worker = WorkerId::new("native-a")?;
    let capture = Capture::new(
        &TenantId::new("owner")?,
        &worker,
        &LeaseId::new("parent"),
        "capture",
        "boot".into(),
    )?;
    let receipt = store.publish(
        capture.clone(),
        &disk,
        ColdDiskSnapshots {
            retention_seconds: NonZeroU64::new(20),
            ..Default::default()
        },
    )?;
    let expiry = receipt
        .reference
        .expires_at
        .context("capture with retention must expire")?;
    store.expire_at(expiry - 1)?;
    assert!(store.existing(&capture)?.is_some());
    store.expire_at(expiry)?;
    assert!(store.existing(&capture)?.is_none());
    assert!(!store.directory.join(capture.id.as_str()).exists());
    Ok(())
}

#[test]
fn restores_only_the_retained_disk_owned_by_the_matching_tenant_worker_and_manifest() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let store = Store::new(temp.path())?;
    let owner = TenantId::new("tenant/with spaces")?;
    let worker = WorkerId::new("native-a")?;
    let capture = Capture::new(&owner, &worker, &LeaseId::new("parent"), "attempt-1", "boot-a".into())?;
    let disk = temp.path().join("source");
    std::fs::write(&disk, b"seed")?;
    std::fs::set_permissions(&disk, std::fs::Permissions::from_mode(0o400))?;
    let policy = ColdDiskSnapshots {
        retention_seconds: None,
        ..Default::default()
    };
    let receipt = store.publish(capture.clone(), &disk, policy)?;
    assert_eq!(store.publish(capture.clone(), &disk, policy)?, receipt);
    let metadata = store.directory.join(capture.id.as_str()).join("receipt.json");
    let mut legacy = store.read(capture.id.as_str())?.context("missing capture")?;
    legacy.format = "darwin-cold-disk-v1".into();
    legacy.receipt.reference.id = capture.id.clone();
    std::fs::remove_file(&metadata)?;
    std::fs::write(metadata, serde_json::to_vec(&legacy)?)?;
    let receipt = legacy.receipt;
    assert_eq!(store.existing(&capture)?, Some(receipt.clone()));
    let other = TenantId::new("other")?;
    let wrong_worker = WorkerId::new("native-b")?;
    let boot = temp.path().join("boot");
    for (tenant, target, compat) in [
        (&other, &worker, "boot-a"),
        (&owner, &wrong_worker, "boot-a"),
        (&owner, &worker, "boot-b"),
    ] {
        assert!(
            store
                .restore(tenant, target, &receipt.reference, compat, &boot)
                .is_err()
        );
        assert!(!boot.exists());
    }
    let reopened = Store::new(temp.path())?;
    reopened.restore(&owner, &worker, &receipt.reference, "boot-a", &boot)?;
    assert!(!reopened.delete(&other, &worker, &receipt.reference)?);
    assert!(reopened.delete(&owner, &worker, &receipt.reference)?);
    assert!(!reopened.delete(&owner, &worker, &receipt.reference)?);
    assert!(reopened.existing(&capture)?.is_none());
    assert_eq!(std::fs::read(boot)?, b"seed");
    let fresh = reopened.publish(capture, &disk, policy)?;
    assert_ne!(fresh.reference.id, receipt.reference.id);
    let destination = temp.path().join("next-boot");
    assert!(
        reopened
            .restore(&owner, &worker, &receipt.reference, "boot-a", &destination)
            .is_err()
    );
    assert!(!reopened.delete(&owner, &worker, &receipt.reference)?);
    reopened.restore(&owner, &worker, &fresh.reference, "boot-a", &destination)?;
    Ok(())
}

#[test]
fn pending_publication_retains_its_original_typed_error_message() {
    let error: anyhow::Error = PublicationPendingError.into();
    assert_eq!(error.to_string(), "snapshot publication is awaiting receipt handoff");
    assert!(error.downcast_ref::<PublicationPendingError>().is_some());
}
