use crate::FileOpError;
use trogon_sandbox_contract::FileOpErrorKind;

/// Why a line of `stat` output is not a manifest entry.
#[derive(Debug, Clone, Eq, PartialEq, thiserror::Error)]
pub enum ManifestParseError {
    /// The line does not have the four `|` separated fields.
    #[error("stat output line {line} does not have four fields")]
    MissingFields { line: usize },
    /// The size field of a non-directory line is not an unsigned integer.
    #[error("stat output line {line} has a size that is not a number: {size:?}")]
    BadSize { line: usize, size: String },
}

impl From<ManifestParseError> for FileOpError {
    fn from(error: ManifestParseError) -> Self {
        Self::failed(FileOpErrorKind::Io, error.to_string())
    }
}
