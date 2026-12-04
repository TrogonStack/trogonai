//! Where a linked skill root may read from.

use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use trogonai_harness_config::SkillSymlinkAuthorities;
use trogonai_harness_host::{Environment, FileSystem};
use trogonai_harness_types::path::path_inside;

mod constants;
pub use constants::SYMLINK_AUTHORITIES_VAR;

/// Whether any whole component of `path` is `..`.
#[must_use]
pub fn path_contains_dot_dot(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, Component::ParentDir))
}

/// Parses `TROGONAI_AGENT_SKILL_SYMLINK_AUTHORITIES` into absolute paths.
///
/// The variable is colon-separated. Empty segments, relative paths, and paths
/// containing `..` are skipped.
#[must_use]
pub fn external_symlink_authorities(environment: &dyn Environment) -> Vec<PathBuf> {
    let Some(raw) = environment.var(SYMLINK_AUTHORITIES_VAR) else {
        return Vec::new();
    };
    if raw.is_empty() {
        return Vec::new();
    }

    raw.split(':')
        .map(|entry| entry.trim_matches(|c| matches!(c, ' ' | '\t')))
        .filter(|entry| !entry.is_empty())
        .filter(|entry| Path::new(entry).is_absolute())
        .filter(|entry| !path_contains_dot_dot(Path::new(entry)))
        .map(PathBuf::from)
        .collect()
}

/// Whether `canonical_path` is inside `read_authority` or any extra authority.
#[must_use]
pub fn path_inside_read_authorities(
    read_authority: &Path,
    extra_authorities: &[PathBuf],
    canonical_path: &Path,
) -> bool {
    if path_inside(read_authority, canonical_path) {
        return true;
    }
    extra_authorities
        .iter()
        .any(|authority| path_inside(authority, canonical_path))
}

/// The extra directories linked skills may resolve into, fixed for a session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SymlinkAuthorities {
    directories: Arc<[PathBuf]>,
}

impl SymlinkAuthorities {
    /// The profile's stated directories followed by the environment's.
    ///
    /// A stated directory is canonicalized so a path through a link still
    /// matches the canonical paths it is compared with. One that cannot be
    /// canonicalized yet is kept as written, so it starts matching once the
    /// directory appears.
    pub async fn resolve(
        files: &dyn FileSystem,
        configured: Option<&SkillSymlinkAuthorities>,
        environment: &dyn Environment,
    ) -> Self {
        let mut directories = Vec::new();
        for directory in configured.map_or(&[][..], SkillSymlinkAuthorities::directories) {
            directories.push(
                files
                    .canonicalize(directory)
                    .await
                    .unwrap_or_else(|_| directory.clone()),
            );
        }
        directories.extend(external_symlink_authorities(environment));
        Self {
            directories: directories.into(),
        }
    }

    /// Exactly these directories.
    #[must_use]
    pub fn from_directories(directories: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            directories: directories.into_iter().collect(),
        }
    }

    /// The directories, profile entries first.
    #[must_use]
    pub fn directories(&self) -> &[PathBuf] {
        &self.directories
    }
}

/// The run's current [`SymlinkAuthorities`], shared by everything that reads skills.
///
/// Tools are built before the settings that state the list are read, and a
/// workspace switch reads them again, so the composition holds one of these
/// and replaces its value each time startup state is loaded.
#[derive(Debug, Clone, Default)]
pub struct SharedSymlinkAuthorities {
    current: Arc<RwLock<SymlinkAuthorities>>,
}

impl SharedSymlinkAuthorities {
    /// The value in force now.
    #[must_use]
    pub fn current(&self) -> SymlinkAuthorities {
        self.current.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Makes `authorities` the value every holder sees from now on.
    pub fn replace(&self, authorities: SymlinkAuthorities) {
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = authorities;
    }
}

impl From<SymlinkAuthorities> for SharedSymlinkAuthorities {
    fn from(authorities: SymlinkAuthorities) -> Self {
        Self {
            current: Arc::new(RwLock::new(authorities)),
        }
    }
}

/// Whether a canonical path may be read through a linked skill root.
#[must_use]
pub fn canonical_path_has_read_authority(
    authorities: &SymlinkAuthorities,
    read_authority: &Path,
    canonical_path: &Path,
) -> bool {
    path_inside_read_authorities(read_authority, authorities.directories(), canonical_path)
}

#[cfg(test)]
mod tests;
