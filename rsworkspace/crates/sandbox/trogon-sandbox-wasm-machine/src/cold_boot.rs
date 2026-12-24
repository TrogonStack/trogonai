use std::num::NonZeroU32;

/// Typed cold-boot seed ABI. Length is the capability; callers never infer it from guest bytes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BootEntropy {
    /// Existing Linux, native, browser and module boots: 32 host CSPRNG bytes as `/chosen/rng-seed`.
    #[default]
    LinuxRngSeed,
    /// Managed Darwin ARM64 Image boots: the Linux 32-byte seed plus 256 independent XNU bytes.
    DarwinXnuRandomSeed,
}

impl BootEntropy {
    pub const LINUX_SEED_LEN: usize = 32;
    pub const DARWIN_XNU_SEED_LEN: usize = 256;

    pub const fn seed_len(self) -> usize {
        match self {
            Self::LinuxRngSeed => Self::LINUX_SEED_LEN,
            Self::DarwinXnuRandomSeed => Self::LINUX_SEED_LEN + Self::DARWIN_XNU_SEED_LEN,
        }
    }
}

pub struct ColdBoot<'a> {
    pub memory_mib: NonZeroU32,
    pub kernel: &'a [u8],
    pub initrd: Initrd<'a>,
    pub arguments: &'a str,
    pub entropy: BootEntropy,
}

pub enum Initrd<'a> {
    Raw(&'a [u8]),
    Gzip(&'a [u8]),
}
