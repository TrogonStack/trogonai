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
mod tests {
    use super::*;
    use std::io::Write;
    fn disk(header: &[u8]) -> io::Result<File> {
        let mut file = tempfile::tempfile()?;
        file.set_len(ControlDisk::SIZE as u64)?;
        file.write_all(header)?;
        file.rewind()?;
        Ok(file)
    }
    #[test]
    fn discovery_requires_a_unique_marker_in_either_order() -> io::Result<()> {
        for first in [true, false] {
            let mut list = [disk(b"TRGCTL01")?, disk(b"EFI PART")?];
            if first {
                list.reverse();
            }
            let mut selected = unique_disk(list)?;
            let mut header = [0; 8];
            selected.read_exact(&mut header)?;
            assert!(ControlDisk::has_header(&header));
        }
        assert!(unique_disk([disk(b"TRGCTL01")?, disk(b"TRGCTL01")?]).is_err());
        assert!(unique_disk([disk(b"EFI PART")?]).is_err());
        Ok(())
    }
}
