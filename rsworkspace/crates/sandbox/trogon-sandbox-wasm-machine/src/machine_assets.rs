use std::fs::File;
use std::io::{self, Read as _};
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::path::Path;

use crate::{ColdBoot, Initrd, Machine, MachineError, MachineLimits, Runtime, SparseDisk, packed_disk};

#[derive(Debug, thiserror::Error)]
pub enum ArtifactError {
    #[error("host I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("machine failed: {0}")]
    Machine(#[from] MachineError),
    #[error("invalid disk manifest: {0}")]
    Manifest(#[from] serde_json::Error),
    #[error("invalid packed disk geometry or layout")]
    Disk,
    #[error("packed disk content digest mismatch")]
    Digest,
    #[error("invalid or unsupported machine configuration")]
    Configuration,
    #[error("invalid artifact size or type: {0}")]
    Artifact(std::path::PathBuf),
}

pub fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>, ArtifactError> {
    let f = File::open(path)?;
    let meta = f.metadata()?;
    if !meta.is_file() || meta.len() > limit {
        return Err(ArtifactError::Artifact(path.into()));
    }
    let mut bytes = Vec::new();
    f.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.is_empty() || bytes.len() as u64 > limit {
        return Err(ArtifactError::Artifact(path.into()));
    }
    Ok(bytes)
}

pub struct MachineAssets {
    runtime: Runtime,
    disk: SparseDisk,
}

impl MachineAssets {
    pub fn with_metal(mut self) -> Self {
        self.runtime = self.runtime.with_metal();
        self
    }

    pub fn load(module: &Path, disk: &Path, expected_digest: &str) -> Result<Self, ArtifactError> {
        let disk = packed_disk::load(disk)?;
        if hex::encode(disk.digest()) != expected_digest {
            return Err(ArtifactError::Digest);
        }
        let module = read_limited(module, 64 << 20)?;
        let limits = MachineLimits {
            memory_bytes: NonZeroUsize::new(u32::MAX as usize).ok_or(ArtifactError::Configuration)?,
            fuel_per_operation: NonZeroU64::new(50_000_000_000).ok_or(ArtifactError::Configuration)?,
        };
        Ok(Self {
            runtime: Runtime::compile(&module, limits)?,
            disk,
        })
    }

    pub fn cold_boot(
        self,
        kernel: &Path,
        initrd: &Path,
        memory_mib: NonZeroU32,
        arguments: &str,
    ) -> Result<Machine, ArtifactError> {
        if memory_mib.get() > 2048 {
            return Err(ArtifactError::Configuration);
        }
        let kernel = read_limited(kernel, 256 << 20)?;
        let initrd = read_limited(initrd, 512 << 20)?;
        Ok(self.runtime.cold_boot(
            self.disk,
            ColdBoot {
                memory_mib,
                kernel: &kernel,
                arguments,
                initrd: if initrd.starts_with(&[0x1f, 0x8b]) {
                    Initrd::Gzip(&initrd)
                } else {
                    Initrd::Raw(&initrd)
                },
            },
        )?)
    }

    pub fn restore(self, path: &Path) -> Result<Machine, ArtifactError> {
        let checkpoint = read_limited(path, u64::from(u32::MAX) + crate::checkpoint::HEADER as u64)?;
        Ok(self.runtime.restore_checkpoint(self.disk, &checkpoint)?)
    }
}
