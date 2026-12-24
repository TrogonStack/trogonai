//! Directories a person lets symlinked skills resolve into.

use std::path::{Component, Path, PathBuf};

use serde_json::Value;

mod constants;
pub use constants::{MAX_SKILL_SYMLINK_AUTHORITIES, SKILL_SYMLINK_AUTHORITIES_KEY};

/// Why a stated list could not be taken.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SkillSymlinkAuthoritiesError {
    /// The value is not a list.
    #[error("skill_symlink_authorities is not a list")]
    NotAList,
    /// The list names more directories than the runtime will hold.
    #[error("skill_symlink_authorities names more than {MAX_SKILL_SYMLINK_AUTHORITIES} directories")]
    TooMany,
    /// An entry is not text.
    #[error("skill_symlink_authorities entry {index} is not a path")]
    NotAPath {
        /// Where in the list it is.
        index: usize,
    },
    /// An entry is relative, so it would mean a different place in every directory.
    #[error("skill_symlink_authorities entry {index} is not an absolute path")]
    Relative {
        /// Where in the list it is.
        index: usize,
    },
    /// An entry climbs with `..`, so it does not say plainly where it ends up.
    #[error("skill_symlink_authorities entry {index} contains a .. component")]
    ParentTraversal {
        /// Where in the list it is.
        index: usize,
    },
}

/// A validated list of absolute directories, as one settings layer stated it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillSymlinkAuthorities {
    directories: Vec<PathBuf>,
}

impl SkillSymlinkAuthorities {
    /// Reads the list a settings file stated.
    ///
    /// # Errors
    ///
    /// Returns the first thing wrong with the list; a list is taken whole or
    /// not at all.
    pub fn parse(value: &Value) -> Result<Self, SkillSymlinkAuthoritiesError> {
        let entries = value.as_array().ok_or(SkillSymlinkAuthoritiesError::NotAList)?;
        if entries.len() > MAX_SKILL_SYMLINK_AUTHORITIES {
            return Err(SkillSymlinkAuthoritiesError::TooMany);
        }
        let directories = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let path = Path::new(entry.as_str().ok_or(SkillSymlinkAuthoritiesError::NotAPath { index })?);
                if !path.is_absolute() {
                    return Err(SkillSymlinkAuthoritiesError::Relative { index });
                }
                if path.components().any(|component| component == Component::ParentDir) {
                    return Err(SkillSymlinkAuthoritiesError::ParentTraversal { index });
                }
                Ok(path.to_path_buf())
            })
            .collect::<Result<_, _>>()?;
        Ok(Self { directories })
    }

    /// The directories, in the order they were stated.
    #[must_use]
    pub fn directories(&self) -> &[PathBuf] {
        &self.directories
    }
}

#[cfg(test)]
mod tests;
