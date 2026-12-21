//! Directories a workspace walk does not descend into.

use std::path::{Component, Path};

mod constants;
pub use constants::IGNORED_DIRECTORY_NAMES;

/// Whether a name is one of the skipped directories.
///
/// The match is exact, so `node_modules_backup` is a directory the user wrote
/// and not one a tool generated.
#[must_use]
pub fn is_ignored_directory_name(name: &str) -> bool {
    IGNORED_DIRECTORY_NAMES.contains(&name)
}

/// Whether any component of a path is a skipped directory.
///
/// The last component is tested like the rest, so a file named `build` is skipped too.
#[must_use]
pub fn path_contains_ignored_directory(path: impl AsRef<Path>) -> bool {
    path.as_ref().components().any(|component| match component {
        Component::Normal(name) => name.to_str().is_some_and(is_ignored_directory_name),
        _ => false,
    })
}

#[cfg(test)]
mod tests;
