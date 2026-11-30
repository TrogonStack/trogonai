use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;

/// The destination must be absent in an operator-owned directory.
pub(crate) fn copy_private(source: &Path, destination: &Path) -> io::Result<()> {
    let from = CString::new(source.as_os_str().as_bytes())?;
    let to = CString::new(destination.as_os_str().as_bytes())?;
    if unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if !matches!(
        error.raw_os_error(),
        Some(libc::EXDEV | libc::ENOTSUP | libc::EINVAL | libc::ENOSYS)
    ) {
        return Err(error);
    }
    let source = File::open(source)?;
    let meta = source.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "guest disk must be a regular file",
        ));
    }
    let output = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(destination)?;
    let end = meta.len();
    output.set_len(end)?;
    let mut at = 0;
    let mut buf = vec![0; 1024 * 1024];
    let mut sparse_seek = true;
    while at < end {
        if crate::lease::stopping() {
            return Err(io::Error::new(ErrorKind::Interrupted, "lease ended during disk copy"));
        }
        let mut limit = end;
        if sparse_seek {
            match seek(source.as_raw_fd(), at, libc::SEEK_DATA) {
                Ok(data) => {
                    at = data;
                    limit = seek(source.as_raw_fd(), at, libc::SEEK_HOLE)?.min(end);
                    if limit <= at {
                        return Err(io::Error::other("invalid sparse disk extent"));
                    }
                }
                Err(err) if err.raw_os_error() == Some(libc::ENXIO) => break,
                Err(err) if matches!(err.raw_os_error(), Some(libc::EINVAL | libc::ENOTSUP)) => sparse_seek = false,
                Err(err) => return Err(err),
            }
        }
        while at < limit {
            if crate::lease::stopping() {
                return Err(io::Error::new(ErrorKind::Interrupted, "lease ended during disk copy"));
            }
            let n = (limit - at).min(buf.len() as u64) as usize;
            source.read_exact_at(&mut buf[..n], at)?;
            if sparse_seek || buf[..n].iter().any(|byte| *byte != 0) {
                output.write_all_at(&buf[..n], at)?;
            }
            at += n as u64;
        }
    }
    Ok(())
}

fn seek(fd: RawFd, offset: u64, whence: libc::c_int) -> io::Result<u64> {
    let pos = unsafe { libc::lseek(fd, i64::try_from(offset).map_err(io::Error::other)?, whence) };
    if pos < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(pos as u64)
    }
}
