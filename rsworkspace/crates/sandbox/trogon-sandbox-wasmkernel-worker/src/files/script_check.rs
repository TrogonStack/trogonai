use trogon_sandbox_contract::FileOpErrorKind;

use crate::files::constants::{EXIT_EXISTS, EXIT_IS_A_DIRECTORY, EXIT_NOT_A_DIRECTORY, EXIT_NOT_A_FILE};
use crate::files::{FileError, FilePath};
use crate::script_output::ScriptOutput;

/// The script's output, or what its exit status and its error text say about `path`.
pub(super) fn checked(output: ScriptOutput, path: &FilePath) -> Result<ScriptOutput, FileError> {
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
            return Err(FileError::NotFound {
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
    Err(FileError::Failed {
        path: path.given().to_owned(),
        kind,
        message,
    })
}

#[cfg(test)]
mod tests;
