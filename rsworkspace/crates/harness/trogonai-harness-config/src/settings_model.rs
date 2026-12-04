//! The model name and the refusal that settings values share.
//!
//! These sit apart from the change vocabulary so the readers of a settings file
//! can name a model without depending on how a change to the file is described.

use std::path::PathBuf;

use trogonai_harness_types::ModelId;
use trogonai_harness_workspace::MAX_ADDITIONAL_DIRECTORIES;

mod constants;
pub use constants::MAX_MODEL_BYTES;
pub(crate) use constants::MODEL_PADDING;

/// Why a value cannot go into a settings file.
///
/// The arms are kept apart here because the message is the only thing a person ever sees about
/// a refused change, and "this is not a path" and "that is one directory too many" are not the
/// same problem to go fix.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidFieldError {
    /// A model name was empty, too long, padded with blanks, or held a control
    /// character.
    #[error("a settings file holds a model name as unpadded text with no control characters in it")]
    Model,
    /// A path was empty, relative, too long, not text, or held a NUL byte.
    #[error("a settings file holds `{0}` as an absolute path, and this is not one")]
    Path(PathBuf),
    /// More directories were named than the runtime tracks.
    #[error("a settings file holds at most {MAX_ADDITIONAL_DIRECTORIES} additional directories")]
    TooManyDirectories,
    /// The same configured spelling was named twice in one set of sources.
    #[error("`{0}` was named twice in one set of saved sources")]
    DuplicateSource(PathBuf),
    /// A workspace MCP server name was empty, too long, or held a control character.
    #[error("a settings file holds a workspace MCP server name as unpadded text with no control characters in it")]
    McpServerName,
}

/// The former name of [`InvalidFieldError`].
pub type InvalidField = InvalidFieldError;

/// A model name a settings file can hold.
///
/// [`ModelId`] asks only that a model be named. This asks the rest of what a
/// file has to survive: that the name fit, that it be the name and not the name
/// with a newline after it, and that nothing in it can move a terminal cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsModel(ModelId);

impl SettingsModel {
    /// Wraps a model name a settings file can hold.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidFieldError::Model`] when the name is empty, longer than
    /// [`MAX_MODEL_BYTES`], padded with blanks, or holds a control character.
    pub fn new(raw: impl Into<String>) -> Result<Self, InvalidFieldError> {
        let raw = raw.into();
        if raw.is_empty() || raw.len() > MAX_MODEL_BYTES {
            return Err(InvalidFieldError::Model);
        }
        if raw.trim_matches(MODEL_PADDING) != raw {
            return Err(InvalidFieldError::Model);
        }
        if raw.bytes().any(|byte| byte.is_ascii_control()) {
            return Err(InvalidFieldError::Model);
        }
        ModelId::new(raw).map(Self).map_err(|_| InvalidFieldError::Model)
    }

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// The name as the identifier the rest of the runtime passes around.
    #[must_use]
    pub const fn model_id(&self) -> &ModelId {
        &self.0
    }

    /// The identifier, consuming the wrapper.
    #[must_use]
    pub fn into_model_id(self) -> ModelId {
        self.0
    }
}
