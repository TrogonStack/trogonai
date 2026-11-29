//! Profile storage selection, independent from the process home directory.

use crate::{Environment, HomeDirectory, profile_home};
use trogonai_harness_types::Profile;

/// An explicit profile root that cannot be used safely.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("TROGONAI_AGENT_HOME must name an absolute profile directory distinct from HOME and the filesystem root")]
pub struct InvalidProfileRootError;

/// Selects storage without opening or creating any directories.
///
/// # Errors
/// Returns an error for an invalid explicit selection, without falling back.
pub fn selected_profile(environment: &dyn Environment) -> Result<Option<Profile>, InvalidProfileRootError> {
    let home = profile_home(environment);
    if environment.contains("TROGONAI_AGENT_HOME") && environment.var("TROGONAI_AGENT_HOME").is_none() {
        return Err(InvalidProfileRootError);
    }
    let Some(raw) = environment.var("TROGONAI_AGENT_HOME").filter(|value| !value.is_empty()) else {
        return Ok(home.map(Profile::in_home));
    };
    let root = HomeDirectory::new(raw).ok_or(InvalidProfileRootError)?;
    let spelling = root.as_str().trim_end_matches('/');
    if spelling.is_empty()
        || spelling.chars().any(char::is_control)
        || spelling.split(['/', '\\']).any(|part| part == "." || part == "..")
    {
        return Err(InvalidProfileRootError);
    }
    let path = std::path::Path::new(spelling);
    if path.file_name().is_none() || path.parent().is_none() || home.as_ref().is_some_and(|home| home.as_path() == path)
    {
        return Err(InvalidProfileRootError);
    }
    Ok(Some(Profile::at(path)))
}

#[cfg(test)]
mod tests;
