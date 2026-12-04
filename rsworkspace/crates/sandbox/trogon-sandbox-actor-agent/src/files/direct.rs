use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;
use std::path::{Component, Path};

use nix::errno::Errno;
use nix::fcntl::{OFlag, open, openat};
use nix::sys::stat::{Mode, mkdirat};

pub(super) enum Access {
    Read,
    Write,
}

pub(super) fn regular(path: &Path, access: Access) -> io::Result<File> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("expected a regular file name"))?;
    let directory = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC | OFlag::O_NOFOLLOW;
    let parent = path.parent().unwrap_or(Path::new("."));
    let (anchor, relative) = anchor(parent);
    if relative
        .components()
        .any(|part| matches!(part, Component::ParentDir | Component::Prefix(_)))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "parent traversal in a direct file path",
        ));
    }
    let mut fd = open(anchor, directory, Mode::empty())?;
    for component in relative.components() {
        let Component::Normal(part) = component else {
            continue;
        };
        fd = match openat(&fd, part, directory, Mode::empty()) {
            Err(Errno::ENOENT) if matches!(access, Access::Write) => {
                match mkdirat(&fd, part, Mode::from_bits_truncate(0o777)) {
                    Ok(()) | Err(Errno::EEXIST) => {}
                    Err(error) => return Err(error.into()),
                }
                openat(&fd, part, directory, Mode::empty())?
            }
            result => result?,
        };
    }
    let flags = match access {
        Access::Read => OFlag::O_RDONLY,
        Access::Write => OFlag::O_WRONLY | OFlag::O_CREAT,
    };
    let fd: OwnedFd = openat(
        &fd,
        name,
        flags | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC,
        Mode::from_bits_truncate(0o666),
    )?;
    let file = File::from(fd);
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "expected a regular file"));
    }
    Ok(file)
}

// Darwin uses root-owned aliases for these standard system directories.
fn anchor(parent: &Path) -> (&Path, &Path) {
    #[cfg(target_os = "macos")]
    for (alias, target) in [
        ("/tmp", "/private/tmp"),
        ("/var", "/private/var"),
        ("/etc", "/private/etc"),
    ] {
        if let Ok(relative) = parent.strip_prefix(alias)
            && let Ok(link) = std::fs::read_link(alias)
            && Path::new("/").join(link) == Path::new(target)
        {
            return (Path::new(target), relative);
        }
    }
    (
        if parent.is_absolute() {
            Path::new("/")
        } else {
            Path::new(".")
        },
        parent,
    )
}
