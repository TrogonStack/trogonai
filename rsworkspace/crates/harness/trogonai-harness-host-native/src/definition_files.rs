//! Agent definition parts kept as Markdown files in one directory.
//!
//! Part `name` lives in `<directory>/<name>.md`. A missing file is an absent
//! part, which leaves the agent on its built-in text for it.

use std::io::{self, Read as _};
use std::path::Path;

mod constants;
pub use constants::{MAX_DEFINITION_BYTES, MAX_DEFINITION_NAME_BYTES};

/// Why a part could not be read.
#[derive(Debug, thiserror::Error)]
pub enum DefinitionReadError {
    /// The name is not 1 to 64 bytes of lowercase letters, digits, and dashes.
    #[error("{0:?} is not a definition part name")]
    InvalidName(String),
    /// The file is larger than [`MAX_DEFINITION_BYTES`].
    #[error("definition part {0:?} is larger than {MAX_DEFINITION_BYTES} bytes")]
    TooLarge(String),
    /// The file is not UTF-8 text.
    #[error("definition part {0:?} is not UTF-8 text")]
    NotText(String),
    /// The file exists but could not be read.
    #[error("definition part {name:?} could not be read: {source}")]
    Io {
        /// The part.
        name: String,
        /// The read failure.
        source: io::Error,
    },
}

/// Whether `name` has the shape a definition part name must have.
///
/// Checked before the name is joined onto a path, so no name can reach a file
/// outside the directory.
#[must_use]
pub fn is_definition_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_DEFINITION_NAME_BYTES
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// The text of part `name` in `directory`, or `None` when it has no file.
pub fn read_definition_part(directory: &Path, name: &str) -> Result<Option<String>, DefinitionReadError> {
    if !is_definition_name(name) {
        return Err(DefinitionReadError::InvalidName(name.to_owned()));
    }
    let io_error = |source| DefinitionReadError::Io {
        name: name.to_owned(),
        source,
    };
    let file = match std::fs::File::open(directory.join(format!("{name}.md"))) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(io_error(source)),
    };
    // One byte past the limit is enough to know a part is too large, so a huge
    // file is never read whole.
    let mut bytes = Vec::new();
    file.take(MAX_DEFINITION_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.len() > MAX_DEFINITION_BYTES {
        return Err(DefinitionReadError::TooLarge(name.to_owned()));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| DefinitionReadError::NotText(name.to_owned()))
}

#[cfg(test)]
mod tests;
