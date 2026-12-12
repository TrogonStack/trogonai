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
        print_event(&event);
    }
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        debug_remnants,
        reason = "This function writes the established CLI output rather than service telemetry."
    )
)]
fn print_event(event: &str) {
    println!("{event}");
}

#[cfg(test)]
mod tests;
