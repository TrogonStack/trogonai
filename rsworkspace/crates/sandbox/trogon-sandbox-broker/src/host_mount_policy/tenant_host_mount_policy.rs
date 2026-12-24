use serde::{Deserialize, Serialize};

use crate::host_mount_path::HostMountPath;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TenantHostMountPolicy {
    pub path_prefixes: Vec<String>,
}

impl TenantHostMountPolicy {
    pub(crate) fn permits(&self, path: HostMountPath<'_>) -> bool {
        self.path_prefixes
            .iter()
            .filter_map(|prefix| HostMountPath::new(prefix).ok())
            .any(|prefix| prefix.contains(path))
    }
}
