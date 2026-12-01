use std::fs::File;
use std::io::{self, Read, Seek};
use std::os::unix::fs::FileTypeExt;

use trogon_sandbox_actor_agent::ControlDisk;

/// Darwin enumerates disks as they appear. Only inspect whole block devices.
pub(crate) fn find_control_disk() -> io::Result<File> {
    let mut devices = Vec::new();
    for entry in std::fs::read_dir("/dev")? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix("disk"))
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
            && entry.file_type()?.is_block_device()
        {
            devices.push(File::open(entry.path())?);
        }
    }
    unique_disk(devices)
}

fn unique_disk(devices: impl IntoIterator<Item = File>) -> io::Result<File> {
    let mut found = None;
    let mut sector = [0; 512];
    for mut device in devices {
        device.read_exact(&mut sector)?;
        if ControlDisk::has_header(&sector) {
            if found.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "multiple guest control disks",
                ));
            }
            device.rewind()?;
            found = Some(device);
        }
    }
    found.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "guest control disk missing"))
}

#[cfg(test)]
mod tests;
