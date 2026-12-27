use serde::{Deserialize, Serialize};

/// Why a request was refused or failed. Codes that mirror a wasmkernel error keep its name.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The peer broke the protocol. The host exits after sending it.
    Protocol,
    /// The peers speak different versions. The host exits after sending it.
    VersionMismatch,
    /// Another request with this id has not ended yet.
    DuplicateId,
    /// The request would exceed a limit the operator set.
    LimitReached,
    /// The command, its environment and its cwd are longer than the guest takes at once.
    CommandTooLong,
    FileTooLarge,
    /// The guest refused the file operation. The message is the guest's own.
    FileError,
    /// A save was asked for while a command or file operation runs.
    Busy,
    SandboxEnded,
    /// The saved state does not fit this host or did not start.
    RestoreFailed,
    Other,
}
