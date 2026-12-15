//! Anonymous in-memory files bubblewrap reads through inherited descriptors.

use std::ffi::CStr;
use std::fs::File;
use std::io::{Seek, Write};
use std::os::fd::{FromRawFd, OwnedFd};

use anyhow::Context;
use nix::libc;

/// The NUL-separated argument file bubblewrap reads with `--args`.
pub(super) fn memfd_with_args(args: &[String]) -> anyhow::Result<OwnedFd> {
    let mut file = memfd(c"bwrap-args")?;
    for arg in args {
        file.write_all(arg.as_bytes())?;
        file.write_all(&[0])?;
    }
    file.rewind()?;
    Ok(file.into())
}

/// An anonymous file holding `bytes`, read from the start, for bubblewrap to
/// take through an inherited descriptor.
pub(super) fn memfd_with_bytes(name: &CStr, bytes: &[u8]) -> anyhow::Result<OwnedFd> {
    let mut file = memfd(name)?;
    file.write_all(bytes)?;
    file.rewind()?;
    Ok(file.into())
}

fn memfd(name: &CStr) -> anyhow::Result<File> {
    let raw = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    if raw < 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| format!("creating {}", name.to_string_lossy()));
    }
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(raw) }))
}
