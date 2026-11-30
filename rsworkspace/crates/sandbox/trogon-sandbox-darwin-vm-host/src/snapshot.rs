use serde::Deserialize;
use serde_json::json;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(try_from = "String")]
pub(crate) struct SnapshotId(String);

impl TryFrom<String> for SnapshotId {
    type Error = &'static str;
    fn try_from(id: String) -> Result<Self, Self::Error> {
        if !(1..=64).contains(&id.len())
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err("invalid snapshot id");
        }
        Ok(Self(id))
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Request {
    Snapshot { id: SnapshotId, guest_synced: bool },
}

impl Request {
    pub(crate) fn refuse(&self, reason: &str) -> std::io::Result<()> {
        let Self::Snapshot { id, .. } = self;
        crate::emit(json!({"state":"snapshot_refused","id":id.0,"reason":reason}))
    }
}

#[cfg(target_os = "macos")]
mod store {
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
    mod tests {
        use super::*;
        #[test]
        fn cannot_overwrite_another_hosts_copy() -> io::Result<()> {
            let dir = tempfile::tempdir()?;
            std::fs::set_permissions(dir.path(), Permissions::from_mode(0o700))?;
            let source = dir.path().join("root");
            std::fs::write(&source, b"parent")?;
            let id = SnapshotId::try_from("receipt".to_owned()).map_err(io::Error::other)?;
            let mut owner = Store::new(dir.path())?;
            owner.capture(&id, &source)?;
            std::fs::write(&source, b"child")?;
            assert!(owner.already_saved(&id));
            let mut other = Store::new(dir.path())?;
            assert!(!other.already_saved(&id));
            assert!(matches!(other.capture(&id, &source), Err(err) if err.kind() == io::ErrorKind::AlreadyExists));
            assert_eq!(std::fs::read(owner.path(&id))?, b"parent");
            Ok(())
        }
    }
}
#[cfg(target_os = "macos")]
pub(crate) use store::Store;

#[cfg(target_os = "macos")]
pub(crate) fn saved(id: &SnapshotId) -> std::io::Result<()> {
    crate::emit(json!({"state":"snapshot_saved","id":id.0}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_paths_and_missing_quiescence_field() {
        for id in [".", "../escape", "a/b", "", "file.img", "a:b"] {
            assert!(SnapshotId::try_from(id.to_owned()).is_err());
        }
        assert!(serde_json::from_str::<Request>(r#"{"op":"snapshot","id":"snap"}"#).is_err());
    }
}
