use trogon_sandbox_contract::{FileOpErrorKind, FileOpResponse, LeaseError};
use trogon_sandbox_file_ops::FileOpError;

use crate::commands::CommandError;
use crate::files::FilePath;
use crate::files::constants::{EXIT_EXISTS, EXIT_IS_A_DIRECTORY, EXIT_NOT_A_DIRECTORY, EXIT_NOT_A_FILE};
use crate::script_output::ScriptOutput;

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
    /// The script's output, or what its exit status and its error text say about `path`.
    pub(super) fn check(output: ScriptOutput, path: &FilePath) -> Result<ScriptOutput, Self> {
        if output.exit_code == 0 {
            return Ok(output);
        }
        let stderr = output.stderr();
        let said = |text: &str| stderr.contains(text);
        let kind = match output.exit_code {
            EXIT_EXISTS => FileOpErrorKind::AlreadyExists,
            EXIT_NOT_A_DIRECTORY => FileOpErrorKind::NotADirectory,
            EXIT_IS_A_DIRECTORY => FileOpErrorKind::IsADirectory,
            EXIT_NOT_A_FILE => FileOpErrorKind::InvalidRequest,
            _ if said("Permission denied") || said("Read-only file system") || said("not permitted") => {
                FileOpErrorKind::PermissionDenied
            }
            _ if said("Not a directory") => FileOpErrorKind::NotADirectory,
            _ if said("Is a directory") => FileOpErrorKind::IsADirectory,
            _ if said("not empty") => FileOpErrorKind::DirectoryNotEmpty,
            _ if said("File exists") => FileOpErrorKind::AlreadyExists,
            _ if said("No such file") || said("nonexistent directory") => {
                return Err(Self::NotFound {
                    path: path.given().to_owned(),
                });
            }
            _ => FileOpErrorKind::Io,
        };
        let message = match output.exit_code {
            EXIT_EXISTS => "already exists".to_owned(),
            EXIT_NOT_A_DIRECTORY => "is not a directory".to_owned(),
            EXIT_IS_A_DIRECTORY => "is a directory".to_owned(),
            EXIT_NOT_A_FILE => "is not a regular file".to_owned(),
            code if stderr.is_empty() => format!("the operation ended with {code}"),
            _ => stderr,
        };
        Err(Self::Failed {
            path: path.given().to_owned(),
            kind,
            message,
        })
    }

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

#[cfg(test)]
mod tests;
