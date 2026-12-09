use std::path::PathBuf;

#[derive(Clone, Copy, Eq, PartialEq, Debug, clap::ValueEnum)]
pub enum CelestoSize {
    Micro,
    Small,
    Standard,
    Memory,
    Large,
    Xl,
}

impl CelestoSize {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Micro => "micro",
            Self::Small => "small",
            Self::Standard => "standard",
            Self::Memory => "memory",
            Self::Large => "large",
            Self::Xl => "xl",
        }
    }

    pub(crate) const fn vcpus(self) -> u32 {
        match self {
            Self::Micro | Self::Small => 1,
            Self::Standard | Self::Memory => 2,
            Self::Large => 4,
            Self::Xl => 8,
        }
    }

    pub(crate) const fn memory_mib(self) -> u32 {
        match self {
            Self::Micro => 1908,
            Self::Small | Self::Standard => 3815,
            Self::Memory => 7630,
            Self::Large => 15259,
            Self::Xl => 30518,
        }
    }

    pub(crate) const fn disk_mib(self) -> u32 {
        match self {
            Self::Micro => 19074,
            Self::Small => 23842,
            Self::Standard => 28611,
            Self::Memory => 38147,
            Self::Large => 57221,
            Self::Xl => 95368,
        }
    }
}

pub struct CelestoConfig {
    pub template: String,
    pub template_version: Option<String>,
    pub size: CelestoSize,
    pub state_dir: PathBuf,
    pub max_leases: u32,
    pub worker_id: Option<trogon_sandbox_contract::WorkerId>,
}

impl CelestoConfig {
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(self.max_leases > 0, "Celesto max leases must be positive");
        anyhow::ensure!(
            !self.template.is_empty()
                && self.template.len() <= 64
                && self
                    .template
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
            "Celesto template must be a lease-compatible template identifier"
        );
        anyhow::ensure!(
            self.template_version.as_ref().is_none_or(|version| {
                !version.is_empty() && version.len() <= 128 && !version.chars().any(char::is_control)
            }),
            "Celesto template version must be 1 to 128 bytes without control characters"
        );
        Ok(())
    }
}
