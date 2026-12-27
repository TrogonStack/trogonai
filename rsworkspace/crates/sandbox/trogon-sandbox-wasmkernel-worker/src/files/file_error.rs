use trogon_sandbox_contract::{FileOpErrorKind, FileOpResponse, LeaseError};
use trogon_sandbox_file_ops::FileOpError;

use crate::commands::CommandError;

/// Why a file operation did nothing.
#[derive(Debug, thiserror::Error)]
pub(crate) enum FileError {
    #[error("the path is empty or holds a NUL byte")]
    InvalidPath,
    #[error("the root folder cannot be written, renamed or removed")]
    Root,
    #[error("as_user must be user or root, the accounts of the guest")]
    User,
    #[error("{path}: not found")]
    NotFound { path: String },
    #[error("{path}: {message}")]
    Failed {
        path: String,
        kind: FileOpErrorKind,
        message: String,
    },
    #[error("{path} is {bytes} bytes, over the {max} one read returns; read it in ranges with a file operation")]
    TooLarge { path: String, bytes: u64, max: u64 },
    #[error("the guest's answer cannot be read")]
    Unreadable,
    #[error(transparent)]
    Operation(#[from] FileOpError),
    #[error(transparent)]
    Command(#[from] CommandError),
}

impl FileError {
    pub(crate) fn denial(self) -> LeaseError {
        match self {
            Self::Command(error) => error.denial(),
            Self::InvalidPath | Self::Root | Self::User => LeaseError::InvalidSpec {
                reason: self.to_string(),
            },
            Self::TooLarge { path, bytes, max } => LeaseError::FileTooLargeForTransport {
                path,
                bytes,
                max_payload_bytes: max,
            },
            _ => LeaseError::Backend {
                message: self.to_string(),
            },
        }
    }

    pub(super) fn response(self) -> FileOpResponse {
        let kind = match self {
            Self::NotFound { path } => return FileOpResponse::NotFound { path },
            Self::Operation(error) => return error.into(),
            Self::Command(error) => return FileOpResponse::Denied(error.denial()),
            Self::User => {
                return FileOpResponse::Unsupported {
                    message: self.to_string(),
                };
            }
            Self::Failed { kind, .. } => kind,
            Self::InvalidPath | Self::Root => FileOpErrorKind::InvalidPath,
            Self::TooLarge { .. } => FileOpErrorKind::TooLarge,
            Self::Unreadable => FileOpErrorKind::Io,
        };
        FileOpResponse::Failed {
            kind,
            message: self.to_string(),
        }
    }
}
