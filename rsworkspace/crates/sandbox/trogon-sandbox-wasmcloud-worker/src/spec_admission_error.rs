/// Why a spec asks for something the wasmCloud worker cannot provide. Every variant names the
/// refused field, so a caller can tell the user what to remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SpecAdmissionError {
    #[error("only a registry image is supported, not a snapshot or module image")]
    UnsupportedImage,
    #[error("this guest registry requires an explicit operator allowlist entry")]
    GuestRegistry,
    #[error("registry-image pull_secret is not supported")]
    PullSecret,
    #[error("only an empty workspace is supported")]
    Workspace,
    #[error("wasi_capabilities.preopens are not supported: the guest has no filesystem")]
    Preopens,
    #[error("wasi_capabilities.allowed_egress is not supported: the guest has no network")]
    AllowedEgress,
    #[error("mounts are not supported")]
    Mounts,
    #[error("drives are not supported")]
    Drives,
    #[error("exposed_ports are not supported")]
    ExposedPorts,
    #[error("boot_mode bare is not supported")]
    BootOverride,
    #[error("secret_bindings are not supported")]
    Secrets,
    #[error("snapshot_out is not supported: nothing persists after the run")]
    Snapshots,
    #[error("only a deny-all (or unset) network_policy is supported")]
    Network,
    #[error("platform options are not supported")]
    Platform,
    #[error("vcpu_millis is not supported")]
    VcpuMillis,
    #[error("disk_mib is not supported")]
    DiskMib,
    #[error("working_dir is not supported")]
    WorkingDir,
    #[error("user is not supported")]
    User,
    #[error("privileged is not supported")]
    Privileged,
    #[error("fs_policy is not supported: the guest has no filesystem")]
    FsPolicy,
}
