use trogon_sandbox_wasmkernel_protocol::ErrorCode;
use wasmkernel_sandbox::Error;

pub(crate) fn error_code(error: &Error) -> ErrorCode {
    match error {
        Error::LimitReached(_) => ErrorCode::LimitReached,
        Error::Busy(_) => ErrorCode::Busy,
        Error::SandboxEnded(_) | Error::OwnerClosed | Error::NoSuchSandbox => ErrorCode::SandboxEnded,
        Error::RestoreFailed(_) => ErrorCode::RestoreFailed,
        Error::FileError(_) => ErrorCode::FileError,
        Error::FileTooLarge => ErrorCode::FileTooLarge,
        _ => ErrorCode::Other,
    }
}
