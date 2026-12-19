use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::path::Path;

use crate::{
    ArtifactError, BootEntropy, ColdBoot, Initrd, Machine, MachineLimits, Runtime, SparseDisk, packed_disk,
    read_limited,
};

pub struct MachineAssets {
    pub(crate) runtime: Runtime,
    pub(crate) disk: SparseDisk,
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
        self.cold_boot_with_entropy(kernel, initrd, memory_mib, arguments, BootEntropy::LinuxRngSeed)
    }

    pub fn cold_boot_managed(
        self,
        kernel: &Path,
        initrd: &Path,
        memory_mib: NonZeroU32,
        arguments: &str,
    ) -> Result<Machine, ArtifactError> {
        let arguments = crate::managed_darwin_boot_args_now(arguments)?;
        self.cold_boot_with_entropy(kernel, initrd, memory_mib, &arguments, BootEntropy::DarwinXnuRandomSeed)
    }

    pub fn cold_boot_with_entropy(
        self,
        kernel: &Path,
        initrd: &Path,
        memory_mib: NonZeroU32,
        arguments: &str,
        entropy: BootEntropy,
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
                entropy,
            },
        )?)
    }

    pub fn restore(self, path: &Path) -> Result<Machine, ArtifactError> {
        let checkpoint = read_limited(path, u64::from(u32::MAX) + crate::checkpoint::HEADER as u64)?;
        Ok(self.runtime.restore_checkpoint(self.disk, &checkpoint)?)
    }
}
