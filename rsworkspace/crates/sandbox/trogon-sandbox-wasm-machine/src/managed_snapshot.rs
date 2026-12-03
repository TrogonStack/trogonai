mod capture_error;
mod capture_id;
mod snapshot_command_input;

use std::fs::{self, OpenOptions};
use std::io::Write as _;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use trogon_sandbox_wasm_machine::Machine;
use zeroize::Zeroizing;

use capture_error::{CaptureError, RefusalReason};
use capture_id::CaptureId;
use snapshot_command_input::CaptureRequest;
pub(crate) use snapshot_command_input::SnapshotCommandInput;

#[derive(serde::Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum CaptureEvent<'a> {
    SnapshotSaved { id: &'a str },
    SnapshotRefused { id: &'a str, reason: RefusalReason },
}

fn persist(directory: &Path, id: &CaptureId, checkpoint: &[u8]) -> Result<(), CaptureError> {
    let path = directory.join(format!("{}.img", id.as_str()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&path)?;
    let saved = (|| {
        file.write_all(checkpoint)?;
        file.sync_all()?;
        let mut permissions = file.metadata()?.permissions();
        permissions.set_readonly(true);
        file.set_permissions(permissions)?;
        file.sync_all()?;
        #[cfg(unix)]
        std::fs::File::open(directory)?.sync_all()?;
        Ok::<_, std::io::Error>(())
    })();
    if let Err(error) = saved {
        let _ = fs::remove_file(path);
        return Err(error.into());
    }
    Ok(())
}

fn save(machine: &mut Machine, directory: Option<&Path>, input: SnapshotCommandInput) -> Result<(), CaptureError> {
    let request = CaptureRequest::try_from(input)?;
    let directory = directory.ok_or(CaptureError::Unavailable)?;
    let checkpoint = Zeroizing::new(machine.disk_checkpoint()?);
    persist(directory, &request.id, &checkpoint)
}

pub(crate) fn capture(machine: &mut Machine, directory: Option<&Path>, input: SnapshotCommandInput) {
    let id = input.id().to_owned();
    let event = match save(machine, directory, input) {
        Ok(()) => CaptureEvent::SnapshotSaved { id: &id },
        Err(error) => CaptureEvent::SnapshotRefused {
            id: &id,
            reason: (&error).into(),
        },
    };
    if let Ok(event) = serde_json::to_string(&event) {
        println!("{event}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            serde_json::from_str::<SnapshotCommandInput>(
                r#"{"op":"snapshot","id":"abc","guest_synced":true,"extra":1}"#
            )
            .is_err()
        );
    }

    #[test]
    fn capture_persists_exact_immutable_bytes_and_preserves_existing_artifacts()
    -> Result<(), Box<dyn std::error::Error>> {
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
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, 0o400);
        }
        Ok(())
    }
}
