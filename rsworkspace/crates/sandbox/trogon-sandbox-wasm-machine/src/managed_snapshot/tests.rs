use super::*;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;

#[test]
fn snapshot_commands_reject_path_escape_unsynced_and_unknown_fields() {
    for id in ["../overlay", "/overlay", "", "with.dot", "with space"] {
        assert!(CaptureId::try_from(id.to_owned()).is_err());
    }
    assert!(
        CaptureRequest::try_from(SnapshotCommandInput::Snapshot {
            id: "abc".into(),
            guest_synced: false
        })
        .is_err()
    );
    assert!(
        serde_json::from_str::<SnapshotCommandInput>(r#"{"op":"snapshot","id":"abc","guest_synced":true,"extra":1}"#)
            .is_err()
    );
}

#[test]
fn capture_persists_exact_immutable_bytes_and_preserves_existing_artifacts() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let id = CaptureId::try_from("snapshot-123abc".to_owned())?;
    let bytes = b"retained-disk-sectors";
    persist(directory.path(), &id, bytes)?;
    let path = directory.path().join("snapshot-123abc.img");
    assert_eq!(fs::read(&path)?, bytes);
    assert!(fs::metadata(&path)?.permissions().readonly());
    assert!(
        matches!(persist(directory.path(), &id, b"replacement"), Err(CaptureError::Storage(error)) if error.kind() == std::io::ErrorKind::AlreadyExists)
    );
    assert_eq!(fs::read(&path)?, bytes);
    #[cfg(unix)]
    {
        assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, 0o400);
    }
    Ok(())
}
