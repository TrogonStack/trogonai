use crate::MemoryCapRejectionError;

/// Why a guest could not be memory capped.
#[derive(Debug, thiserror::Error)]
pub enum MemoryCapError {
    #[error("reading the component memory instances failed: {0}")]
    Read(#[from] wasmparser::BinaryReaderError),
    /// A memory in the guest cannot be capped.
    #[error(transparent)]
    Rejected(MemoryCapRejectionError),
    /// The component could not be read or written back.
    #[error("rewriting the guest component failed: {0}")]
    Reencode(wasm_encoder::reencode::Error<MemoryCapRejectionError>),
}
