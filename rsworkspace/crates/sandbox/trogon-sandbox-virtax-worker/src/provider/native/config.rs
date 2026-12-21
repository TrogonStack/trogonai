use std::path::PathBuf;

use trogon_sandbox_contract::{OciImageRef, WorkerId};

pub struct VirtaxConfig {
    pub api: String,
    pub profiles: super::TenantProfiles,
    pub vx_path: PathBuf,
    pub image: String,
    pub cpus: u32,
    pub memory_mib: u32,
    pub state_dir: PathBuf,
    pub max_leases: u32,
    pub worker_id: Option<WorkerId>,
}

impl VirtaxConfig {
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.max_leases > 0 && self.memory_mib > 0 && (1..=u32::MAX / 1000).contains(&self.cpus),
            "Virtax requires a positive lease limit, memory and representable vCPU allocation"
        );
        let image = OciImageRef::parse_unqualified(&self.image);
        anyhow::ensure!(
            !image.repository.is_empty()
                && !self.image.starts_with('-')
                && !self.image.contains(['\0', '\n', '\r', ' ', '\t'])
                && !image.repository.contains('@')
                && image.allowlist_string() == self.image,
            "Virtax requires an OCI image reference"
        );
        Ok(())
    }
}
