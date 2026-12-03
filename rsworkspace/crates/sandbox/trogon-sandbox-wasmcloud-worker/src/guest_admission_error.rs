/// Why a guest was refused before composition.
#[derive(Debug, thiserror::Error)]
pub enum GuestAdmissionError {
    #[error("guest core modules may not have a start function")]
    CoreStart,
    /// The bytes are not a readable WebAssembly binary.
    #[error("guest is not a readable wasm binary: {0}")]
    Unreadable(#[from] wasmparser::BinaryReaderError),
    /// The binary is a core module.
    #[error("guest is a core module, not a component")]
    NotAComponent,
    /// The component does not export `wasi:cli/run@0.3.0`.
    #[error("guest does not export wasi:cli/run@0.3.0")]
    MissingRun,
    /// The guest imports a WASI preview 2 interface.
    #[error("guest imports {0}, a WASI preview 2 interface; only 0.3.x guests are supported")]
    PreviewTwo(String),
    /// The guest imports a WASI version other than 0.3.x.
    #[error("guest imports {0}, which is not a 0.3.x interface")]
    UnsupportedVersion(String),
    /// The guest imports `wasi:http`, which has no use while egress is deny-only.
    #[error("guest imports {0}: wasi:http is refused because egress is deny-only")]
    Http(String),
    /// The guest imports `wasi:filesystem`.
    #[error("guest imports {0}: wasi:filesystem is refused because leases have no preopens")]
    Filesystem(String),
    /// The guest imports `wasi:sockets`.
    #[error("guest imports {0}: wasi:sockets is refused")]
    Sockets(String),
    /// The guest imports a WASI interface that is not on the allowlist.
    #[error("guest imports {0}, which is not on the allowlist")]
    UnlistedWasi(String),
    /// The guest imports something that is not WASI.
    #[error("guest imports {0}, which is not a WASI interface")]
    NonWasi(String),
}
