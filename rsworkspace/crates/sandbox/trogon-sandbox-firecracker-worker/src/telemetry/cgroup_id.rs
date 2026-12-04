use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// Which cgroup a path named when it was read. A cgroup recreated under the same path gets a
/// new id: cgroupfs uses the kernel's cgroup id as the directory's inode number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CgroupId(pub(crate) u64);

impl CgroupId {
    pub(crate) fn read(cgroup: &Path) -> io::Result<Self> {
        std::fs::metadata(cgroup).map(|metadata| Self(metadata.ino()))
    }
}
