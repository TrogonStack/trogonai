use super::*;
use crate::snapshot_custody::{Capture, ColdDiskSnapshots, Store};
use std::os::unix::fs::PermissionsExt;
use trogon_sandbox_contract::{LeaseId, TenantId, WorkerId};

#[test]
fn retained_snapshots_reject_changed_verified_boot_compatibility_before_restore_effects() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let artifact = |name: &str| -> Result<serde_json::Value> {
        let path = directory.path().join(name);
        std::fs::write(&path, name.as_bytes())?;
        Ok(serde_json::json!({"path":path,"digest":digest_boot_file(&path)?}))
    };
    let baseline = serde_json::json!({
        "host":artifact("host")?, "kernel":artifact("kernel")?,
        "initrd":artifact("initrd")?, "disk":artifact("disk")?,
        "image":{"registry":"registry.example.test","repository":"guest",
            "digest":digest_boot_file(&directory.path().join("disk"))?},
        "boot_args":"console=hvc0", "max_cpus":1, "max_memory_mib":512,
        "startup_seconds":30, "cold_disk_snapshots":{}
    });
    let manifest_path = directory.path().join("manifest.json");
    let compatibility = |manifest: &serde_json::Value| -> Result<String> {
        std::fs::write(&manifest_path, serde_json::to_vec(manifest)?)?;
        Manifest::read_verified(&manifest_path)?.snapshot_compatibility()
    };
    let original = compatibility(&baseline)?;
    let store = Store::new(directory.path())?;
    let tenant = TenantId::new("snapshot-owner")?;
    let worker = WorkerId::new("snapshot-worker")?;
    let capture = Capture::new(
        &tenant,
        &worker,
        &LeaseId::new("parent"),
        "checkpoint",
        original.clone(),
    )?;
    let disk = directory.path().join("captured-disk");
    std::fs::write(&disk, b"retained marker")?;
    std::fs::set_permissions(&disk, std::fs::Permissions::from_mode(0o400))?;
    let receipt = store.publish(capture, &disk, ColdDiskSnapshots::default())?;
    let destination = directory.path().join("baseline-restore");
    store.restore(&tenant, &worker, &receipt.reference, &original, &destination)?;
    assert_eq!(std::fs::read(&destination)?, b"retained marker");

    for field in ["host", "kernel", "initrd", "disk", "image", "boot_args"] {
        let mut changed = baseline.clone();
        match field {
            "image" => changed["image"]["digest"] = artifact("changed-image")?["digest"].clone(),
            "boot_args" => changed["boot_args"] = serde_json::json!("console=hvc0 debug=1"),
            field => {
                let path = directory.path().join(field);
                std::fs::write(&path, format!("changed-{field}"))?;
                changed[field]["digest"] = serde_json::json!(digest_boot_file(&path)?);
            }
        }
        let incompatible = compatibility(&changed)?;
        if matches!(field, "host" | "kernel" | "initrd" | "disk") {
            std::fs::write(directory.path().join(field), field.as_bytes())?;
        }
        assert_eq!(compatibility(&baseline)?, original);
        assert_ne!(incompatible, original, "{field} must enter the compatibility digest");
        let destination = directory.path().join(format!("refused-{field}"));
        assert!(
            store
                .restore(&tenant, &worker, &receipt.reference, &incompatible, &destination)
                .is_err(),
            "retained snapshot accepted changed {field}"
        );
        assert!(!destination.exists(), "refused {field} restore created a destination");
    }
    for accelerator in ["hvf", "kvm", "tcg"] {
        let mut changed = baseline.clone();
        changed["qemu_accelerator"] = serde_json::json!(accelerator);
        std::fs::write(&manifest_path, serde_json::to_vec(&changed)?)?;
        assert!(
            Manifest::read_verified(&manifest_path).is_err(),
            "cold snapshots accepted the {accelerator} backend"
        );
    }
    Ok(())
}
