use std::io;
use std::mem::zeroed;

#[derive(Debug, PartialEq, Eq)]
enum RootMode {
    ReadOnly,
    Writable,
}

fn classify(filesystem: &[libc::c_char], flags: u32) -> io::Result<RootMode> {
    let name: Vec<_> = filesystem
        .iter()
        .take_while(|value| **value != 0)
        .map(|value| *value as u8)
        .collect();
    if name != b"ext4" {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "managed guest root must be ext4",
        ));
    }
    if flags & libc::MNT_ROOTFS as u32 == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "managed filesystem must be the root mount",
        ));
    }
    if flags & libc::MNT_RDONLY as u32 != 0 {
        Ok(RootMode::ReadOnly)
    } else {
        Ok(RootMode::Writable)
    }
}

fn mode() -> io::Result<RootMode> {
    let mut status: libc::statfs = unsafe { zeroed() };
    if unsafe { libc::statfs(c"/".as_ptr(), &mut status) } < 0 {
        return Err(io::Error::last_os_error());
    }
    classify(&status.f_fstypename, status.f_flags)
}

pub(super) fn prepare() -> io::Result<()> {
    if mode()? == RootMode::ReadOnly {
        let status = std::process::Command::new("/sbin/mount")
            .args(["-t", "ext4", "-o", "update,rw", "/dev/disk0s2", "/"])
            .status()?;
        if !status.success() {
            return Err(io::Error::other("managed guest root remount failed"));
        }
    }
    if mode()? != RootMode::Writable {
        return Err(io::Error::new(
            io::ErrorKind::ReadOnlyFilesystem,
            "managed guest root remains read-only",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
