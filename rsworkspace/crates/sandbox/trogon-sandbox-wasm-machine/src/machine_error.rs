#[derive(Debug, thiserror::Error)]
pub enum MachineError {
    #[error("native Metal compute unavailable: {0}")]
    ComputeUnavailable(String),
    #[error("release guest GPU resources before saving the checkpoint")]
    ComputeBusy,
    #[error("machine execution previously trapped")]
    Poisoned,
    #[error("missing kernel or initial disk image")]
    EmptyBootImage,
    #[error("invalid sparse disk geometry")]
    DiskGeometry,
    #[error("invalid packed disk chunk {0}")]
    DiskChunk(u32),
    #[error("could not encode disk identity")]
    DiskIdentity(#[from] serde_json::Error),
    #[error("WebAssembly execution failed: {0}")]
    Wasm(#[from] wasmtime::Error),
    #[error("module does not export machine memory")]
    MissingMemory,
    #[error("a machine buffer exceeds linear memory")]
    InvalidBuffer,
    #[error("the module refused to allocate an input buffer")]
    Allocation,
    #[error("guest memory request exceeds the host memory budget")]
    MemoryBudget,
    #[error("emulator operation failed with status {code}: {detail}")]
    Refused { code: i32, detail: String },
    #[error("could not obtain guest boot entropy")]
    Entropy(#[from] getrandom::Error),
    #[error("guest boot entropy is unusable")]
    BootEntropy,
    #[error("host clock predates the Unix epoch")]
    Clock(#[from] std::time::SystemTimeError),
    #[error("managed Darwin boot clock refused the supplied arguments")]
    ManagedBootClock,
    #[error("unsupported or incomplete machine checkpoint")]
    CheckpointFormat,
    #[error("checkpoint runtime or base disk differs")]
    CheckpointIdentity,
    #[error("checkpoint state digest differs")]
    CheckpointIntegrity,
    #[cfg(feature = "exception-retirement-observation")]
    #[error("exception retirement observation execution failed")]
    ExceptionRetirementExecution,
    #[cfg(feature = "exception-retirement-observation")]
    #[error("exception retirement observation fuel exhausted")]
    ExceptionRetirementOutOfFuel,
    #[cfg(feature = "exception-retirement-observation")]
    #[error("exception retirement observation fuel control failed")]
    ExceptionRetirementFuel,
    #[error("boot observation execution failed")]
    BootObservationExecution,
    #[error("boot observation fuel control failed")]
    BootObservationFuel,
}
