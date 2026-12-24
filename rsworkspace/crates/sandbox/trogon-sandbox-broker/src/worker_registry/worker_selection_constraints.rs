#[derive(Debug, Clone, Copy, Default)]
pub struct WorkerSelectionConstraints<'a> {
    pub guest_spec: Option<(
        &'a trogon_sandbox_contract::TenantId,
        &'a trogon_sandbox_contract::SandboxSpec,
    )>,
    /// A Virtax machine must fit its requested growth ceilings as well as its boot size.
    pub virtax_most_cpus: Option<u64>,
    pub virtax_most_memory_mib: Option<u64>,
    pub guest: Option<trogon_sandbox_contract::GuestTarget>,
    pub isolation_tier: Option<trogon_sandbox_contract::IsolationTier>,
    pub native_volume_bindings: &'a [trogon_sandbox_contract::NativeVolumeBinding],
    pub snapshot_input: Option<trogon_sandbox_contract::ArtifactType>,
    pub snapshot_output: Option<trogon_sandbox_contract::ArtifactType>,
    /// The lease restores a provider-native snapshot, which only a worker that
    /// advertises native snapshots can do.
    pub native_snapshot_input: bool,
    /// This broker's picks that workers' heartbeats may not count yet; a
    /// targeted pick ranks workers by their load with these added.
    pub reserved: Option<&'a super::ReservedLoad>,
}
