//! Where credentials are kept, judged by the path alone.
//!
//! A read of one of these needs someone's say-so even where reading is
//! otherwise free, the workspace included: a session started in a home
//! directory has `~/.ssh` inside its scope, and a search of the workspace walks
//! into `.env`.

use std::path::{Component, Path};

mod constants;
use constants::{CREDENTIAL_FILES, CREDENTIAL_LOCATIONS, TEMPLATE_SUFFIXES};

/// Whether this path is, or lies inside, a place credentials are kept.
///
/// Matched on whole components, so a directory named `.sshd` is not `.ssh`.
#[must_use]
pub fn holds_credentials(path: &Path) -> bool {
    let names: Vec<&str> = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => name.to_str(),
            _ => None,
        })
        .collect();
    names.last().is_some_and(|name| is_credential_file(name))
        || CREDENTIAL_LOCATIONS
            .iter()
            .any(|location| names.windows(location.len()).any(|window| window == *location))
}

fn is_credential_file(name: &str) -> bool {
    CREDENTIAL_FILES.contains(&name)
        || name
            .strip_prefix(".env.")
            .is_some_and(|suffix| !TEMPLATE_SUFFIXES.contains(&suffix))
}
