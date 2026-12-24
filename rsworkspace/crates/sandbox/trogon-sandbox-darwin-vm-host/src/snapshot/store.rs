use super::SnapshotId;
use std::collections::BTreeMap;
use std::fs::{File, Metadata, Permissions};
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub(crate) struct Store {
    dir: PathBuf,
    completed: BTreeMap<SnapshotId, (u64, u64)>,
}

impl Store {
    pub(crate) fn new(dir: &Path) -> io::Result<Self> {
        let metadata = dir.symlink_metadata()?;
        if !metadata.is_dir() || metadata.mode() & 0o077 != 0 || metadata.uid() != unsafe { libc::geteuid() } {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "snapshot directory must be private and worker-owned",
            ));
        }
        Ok(Self {
            dir: dir.canonicalize()?,
            completed: BTreeMap::new(),
        })
    }

    pub(crate) fn already_saved(&self, id: &SnapshotId) -> bool {
        self.completed.get(id).is_some_and(|identity| {
            self.path(id)
                .symlink_metadata()
                .is_ok_and(|meta| meta.is_file() && identity_of(&meta) == *identity)
        })
    }

    fn path(&self, id: &SnapshotId) -> PathBuf {
        self.dir.join(format!("{}.img", id.0))
    }

    pub(crate) fn capture(&mut self, id: &SnapshotId, disk: &Path) -> io::Result<()> {
        let tmp = tempfile::TempDir::new_in(&self.dir)?;
        let path = tmp.path().join("root.img");
        crate::disk::copy_private(disk, &path)?;
        let copied = File::open(&path)?;
        copied.set_permissions(Permissions::from_mode(0o400))?;
        copied.sync_all()?;
        let meta = copied.metadata()?;
        std::fs::hard_link(&path, self.path(id))?;
        self.completed.insert(id.clone(), identity_of(&meta));
        File::open(&self.dir)?.sync_all()?;
        Ok(())
    }
}

fn identity_of(meta: &Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

#[cfg(test)]
mod tests;
