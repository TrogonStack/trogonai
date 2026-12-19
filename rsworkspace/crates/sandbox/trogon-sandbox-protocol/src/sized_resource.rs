/// A spec field that asks for a machine size the worker advertises as a [`ResourceRange`](trogon_sandbox_contract::ResourceRange).
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum SizedResource {
    VcpuMillis,
    MemoryMib,
    DiskMib,
}

/// Writes the spec field's wire name.
impl std::fmt::Display for SizedResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::VcpuMillis => "vcpu_millis",
            Self::MemoryMib => "memory_mib",
            Self::DiskMib => "disk_mib",
        })
    }
}
