use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use serde::{Deserialize, Serialize};
use trogon_sandbox_contract::SandboxId;
use uuid::Uuid;

use super::{LeaseCgroup, LimitGuard, open_directory};

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectoryIdentity {
    device: u64,
    inode: u64,
}

impl DirectoryIdentity {
    fn from_metadata(meta: &Metadata) -> io::Result<Self> {
        if !meta.is_dir() {
            return Err(invalid("cgroup authority must name a directory"));
        }
        Ok(Self {
            device: meta.dev(),
            inode: meta.ino(),
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CgroupReceipt {
    boot: String,
    name: String,
    parent: DirectoryIdentity,
    directory: DirectoryIdentity,
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

#[cfg(target_os = "linux")]
fn boot_id() -> io::Result<Uuid> {
    let raw = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    Uuid::parse_str(raw.trim()).map_err(io::Error::other)
}

impl CgroupReceipt {
    #[cfg(target_os = "linux")]
    pub(crate) fn capture(guard: &LimitGuard, root: &Path) -> io::Result<Self> {
        Self::capture_on_boot(guard, root, boot_id()?)
    }

    fn capture_on_boot(guard: &LimitGuard, root: &Path, boot: Uuid) -> io::Result<Self> {
        let cgroup = guard
            .cgroup
            .as_ref()
            .ok_or_else(|| invalid("launch is outside a delegated cgroup"))?;
        let owned = cgroup
            .owned
            .as_ref()
            .ok_or_else(|| invalid("launch does not own its cgroup"))?;
        if cgroup.path.parent() != Some(root) {
            return Err(invalid("cgroup does not belong to this delegation"));
        }
        cgroup.require_identity(owned)?;
        let name = cgroup
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| invalid("cgroup name is invalid"))?;
        Self::validate_name(name)?;
        Ok(Self {
            boot: boot.simple().to_string(),
            name: name.to_owned(),
            parent: DirectoryIdentity::from_metadata(&fs::symlink_metadata(root)?)?,
            directory: DirectoryIdentity::from_metadata(&owned.metadata()?)?,
        })
    }

    pub(crate) fn encode(&self) -> anyhow::Result<SandboxId> {
        Ok(SandboxId::new(serde_json::to_string(self)?)?)
    }

    pub(crate) fn decode(id: &SandboxId) -> io::Result<Self> {
        serde_json::from_str(id.as_str()).map_err(io::Error::other)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn reopen(&self, root: &Path) -> io::Result<Option<LimitGuard>> {
        self.reopen_on_boot(root, boot_id()?)
    }

    fn reopen_on_boot(&self, root: &Path, boot: Uuid) -> io::Result<Option<LimitGuard>> {
        Self::validate_name(&self.name)?;
        if self.boot != boot.simple().to_string()
            || self.parent != DirectoryIdentity::from_metadata(&fs::symlink_metadata(root)?)?
        {
            return Err(invalid("the recorded boot or cgroup delegation changed"));
        }
        let path = root.join(&self.name);
        // This delegation is private to the configured worker. Its group names are unique
        // and never moved, so absence under the exact root also covers a completed removal
        // whose ledger write was interrupted.
        let owned = match open_directory(&path) {
            Ok(owned) => owned,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                for entry in fs::read_dir(root)? {
                    let entry = entry?;
                    match entry.metadata() {
                        Ok(meta) if meta.is_dir() && self.directory == DirectoryIdentity::from_metadata(&meta)? => {
                            return Err(invalid("the recorded cgroup moved within its delegation"));
                        }
                        Ok(_) => {}
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error),
                    }
                }
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        if self.directory != DirectoryIdentity::from_metadata(&owned.metadata()?)? {
            return Err(invalid("the recorded cgroup changed"));
        }
        let cgroup = LeaseCgroup {
            path,
            owned: Some(owned),
        };
        cgroup.require_identity(
            cgroup
                .owned
                .as_ref()
                .ok_or_else(|| invalid("cgroup directory was not retained"))?,
        )?;
        Ok(Some(LimitGuard { cgroup: Some(cgroup) }))
    }

    fn validate_name(name: &str) -> io::Result<()> {
        if Uuid::parse_str(name).is_ok_and(|uuid| name == uuid.simple().to_string()) {
            Ok(())
        } else {
            Err(invalid("the recorded cgroup name is invalid"))
        }
    }
}

#[cfg(test)]
mod tests;
