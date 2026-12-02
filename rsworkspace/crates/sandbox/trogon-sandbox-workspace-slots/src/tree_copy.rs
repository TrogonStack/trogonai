use std::{fs::File, io, path::Path};

use rustix::fs::{self, AtFlags, Dir, FileType, Mode, OFlags};

use crate::SlotError;

pub(crate) fn copy(source: &Path, destination: &Path) -> Result<bool, SlotError> {
    #[cfg(target_os = "macos")]
    match clone_directory(source, destination) {
        Ok(()) => {
            fs::open(
                destination,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(io::Error::from)?;
            return Ok(true);
        }
        Err(error) if matches!(error.raw_os_error(), Some(libc::EXDEV | libc::ENOTSUP | libc::ENOSYS)) => {}
        Err(error) => return Err(error.into()),
    }
    copy_tree(source, destination)?;
    Ok(false)
}

#[cfg(target_os = "macos")]
fn clone_directory(source: &Path, destination: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    const CLONE_NOFOLLOW: u32 = 0x0001;
    let source = CString::new(source.as_os_str().as_bytes())?;
    let destination = CString::new(destination.as_os_str().as_bytes())?;
    if unsafe { libc::clonefile(source.as_ptr(), destination.as_ptr(), CLONE_NOFOLLOW) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn copy_tree(source: &Path, destination: &Path) -> io::Result<()> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let source = File::from(fs::open(source, flags, Mode::empty())?);
    fs::mkdir(destination, Mode::RWXU)?;
    let destination = File::from(fs::open(destination, flags, Mode::empty())?);
    copy_directory(&source, &destination)
}

fn copy_directory(source: &File, destination: &File) -> io::Result<()> {
    let directory_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    for entry in Dir::read_from(source)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let entry = fs::statat(source, name, AtFlags::SYMLINK_NOFOLLOW)?;
        match FileType::from_raw_mode(entry.st_mode) {
            FileType::Directory => {
                let child = File::from(fs::openat(source, name, directory_flags, Mode::empty())?);
                fs::mkdirat(destination, name, Mode::RWXU)?;
                let output = File::from(fs::openat(destination, name, directory_flags, Mode::empty())?);
                copy_directory(&child, &output)?;
            }
            FileType::Symlink => {
                let link = fs::readlinkat(source, name, Vec::new())?;
                fs::symlinkat(link.as_c_str(), destination, name)?;
            }
            FileType::RegularFile => {
                let input_flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
                let input = File::from(fs::openat(source, name, input_flags, Mode::empty())?);
                let metadata = input.metadata()?;
                if !metadata.is_file() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "workspace template entry changed type",
                    ));
                }
                let output_flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
                let output = File::from(fs::openat(destination, name, output_flags, Mode::RUSR | Mode::WUSR)?);
                copy_regular(&input, &output, &metadata)?;
                output.set_permissions(metadata.permissions())?;
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected file type in workspace template",
                ));
            }
        }
    }
    destination.set_permissions(source.metadata()?.permissions())
}

#[cfg(not(target_os = "linux"))]
fn copy_regular(mut source: &File, mut destination: &File, _metadata: &std::fs::Metadata) -> io::Result<()> {
    io::copy(&mut source, &mut destination)?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn copy_regular(source: &File, destination: &File, metadata: &std::fs::Metadata) -> io::Result<()> {
    use rustix::io::Errno;

    match fs::ioctl_ficlone(destination, source) {
        Ok(()) => Ok(()),
        Err(Errno::XDEV | Errno::NOTSUP | Errno::NOTTY | Errno::INVAL | Errno::NOSYS) => {
            copy_sparse(source, destination, metadata.len())
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(target_os = "linux")]
fn copy_sparse(source: &File, destination: &File, len: u64) -> io::Result<()> {
    use rustix::io::Errno;
    use std::os::unix::fs::FileExt;

    destination.set_len(len)?;
    let mut block = vec![0; len.min(128 * 1024) as usize];
    let mut offset = 0;
    let mut seek_extents = true;
    while offset < len {
        let mut end = len;
        if seek_extents {
            match fs::seek(source, fs::SeekFrom::Data(offset)) {
                Ok(data) if data < len => {
                    offset = data;
                    match fs::seek(source, fs::SeekFrom::Hole(data)) {
                        Ok(hole) if hole > data => end = hole.min(len),
                        Ok(_) => {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "invalid workspace file extent",
                            ));
                        }
                        Err(Errno::INVAL | Errno::NOTSUP) => seek_extents = false,
                        Err(error) => return Err(error.into()),
                    }
                }
                Ok(_) | Err(Errno::NXIO) => break,
                Err(Errno::INVAL | Errno::NOTSUP) => seek_extents = false,
                Err(error) => return Err(error.into()),
            }
        }
        while offset < end {
            let length = (end - offset).min(block.len() as u64) as usize;
            let bytes = &mut block[..length];
            source.read_exact_at(bytes, offset)?;
            if bytes.iter().any(|&byte| byte != 0) {
                destination.write_all_at(bytes, offset)?;
            }
            offset += bytes.len() as u64;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn fallback_preserves_relative_links_and_executable_mode() -> io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let source = fixture.path().join("template");
        let destination = fixture.path().join("slot");
        std::fs::create_dir(&source)?;
        std::fs::write(source.join("entry"), b"workspace fixture")?;
        std::fs::set_permissions(source.join("entry"), std::fs::Permissions::from_mode(0o755))?;
        symlink("entry", source.join("link"))?;
        copy_tree(&source, &destination)?;
        assert_eq!(std::fs::read_link(destination.join("link"))?, Path::new("entry"));
        assert_eq!(
            std::fs::metadata(destination.join("entry"))?.permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(std::fs::read(destination.join("entry"))?, b"workspace fixture");
        assert!(matches!(
            copy_tree(&source, &destination),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists
        ));
        let alias = fixture.path().join("alias");
        symlink(&source, &alias)?;
        assert!(copy_tree(&alias, &fixture.path().join("unexpected")).is_err());
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sparse_fallback_preserves_data_and_holes() -> io::Result<()> {
        use std::os::unix::fs::{FileExt, MetadataExt};

        let fixture = tempfile::tempdir()?;
        let source = File::create_new(fixture.path().join("source"))?;
        let len = 32 * 1024 * 1024;
        let data_at = len / 2;
        source.set_len(len)?;
        source.write_all_at(b"slot", data_at)?;
        drop(source);
        let source = File::open(fixture.path().join("source"))?;
        let output = File::create_new(fixture.path().join("destination"))?;
        copy_sparse(&source, &output, len)?;
        drop(output);
        let output = File::open(fixture.path().join("destination"))?;
        let mut value = [0; 4];
        output.read_exact_at(&mut value, data_at)?;
        assert_eq!(&value, b"slot");
        output.read_exact_at(&mut value, len - 4)?;
        assert_eq!(value, [0; 4]);
        let metadata = output.metadata()?;
        assert_eq!(metadata.len(), len);
        assert!(metadata.blocks() * 512 < len / 2);
        Ok(())
    }
}
