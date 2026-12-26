use trogon_sandbox_protocol::{
    GuestUnsupportedError, NativeOptionsError, PrivilegedUnsupportedError, ResourceUnsupportedError,
    VaultBindingUnsupportedError,
};

/// What a lease asked for that a wasmkernel sandbox cannot give it. Each names the field to change.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SpecAdmissionError {
    #[error("provider_pref must name wasmkernel alone")]
    Provider,
    #[error("a wasmkernel sandbox is an emulated_vm and no other isolation_tier")]
    IsolationTier,
    #[error("the lease requires a capability this worker does not advertise")]
    Capability,
    #[error("region and fallback_regions are not supported")]
    Region,
    #[error(transparent)]
    NativeOptions(#[from] NativeOptionsError),
    #[error("prewarm is not supported")]
    Prewarm,
    #[error("host_imports are not supported")]
    HostImports,
    #[error("a named lease must set persistent to false, because nothing of a sandbox is kept after its lease")]
    Persistent,
    #[error("image must be this worker's template, a registry reference without a pull_secret")]
    Image,
    #[error("only an empty workspace is supported")]
    Workspace,
    #[error("mounts are not supported")]
    Mounts,
    #[error("drives are not supported")]
    Drives,
    #[error("exposed_ports are not supported, because the sandbox has no network")]
    ExposedPorts,
    #[error("network_policy must be deny_all or unset, because the sandbox has no network")]
    Network,
    #[error("snapshot_out is not supported")]
    SnapshotOut,
    #[error("wasi_capabilities are not supported")]
    WasiCapabilities,
    #[error("fs_policy is not supported")]
    FsPolicy,
    #[error("secret_bindings are not supported, because the sandbox has no network to use one on")]
    SecretBindings,
    #[error("platform takes no option but guest")]
    Platform,
    #[error("user must be user or root, the accounts of the guest")]
    User,
    #[error("working_dir must be an absolute path without a NUL byte")]
    WorkingDir,
    #[error("env holds a name that is not a shell variable name or that the worker sets itself")]
    EnvName,
    #[error(
        "env is over {} bytes, which every command of the lease would carry",
        crate::constants::MAX_LEASE_ENV_BYTES
    )]
    EnvTooLong,
    #[error(transparent)]
    Guest(#[from] GuestUnsupportedError),
    #[error(transparent)]
    Privileged(#[from] PrivilegedUnsupportedError),
    #[error(transparent)]
    Resource(#[from] ResourceUnsupportedError),
    #[error(transparent)]
    VaultBinding(#[from] VaultBindingUnsupportedError),
}
