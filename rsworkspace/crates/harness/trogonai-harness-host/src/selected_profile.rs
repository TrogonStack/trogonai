//! Profile storage selection, independent from the process home directory.

use crate::{Environment, HomeDirectory, profile_home};
use trogonai_harness_types::Profile;

/// An explicit profile root that cannot be used safely.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("TROGONAI_AGENT_HOME must name an absolute profile directory distinct from HOME and the filesystem root")]
pub struct InvalidProfileRoot;

/// Selects storage without opening or creating any directories.
///
/// # Errors
/// Returns an error for an invalid explicit selection, without falling back.
pub fn selected_profile(environment: &dyn Environment) -> Result<Option<Profile>, InvalidProfileRoot> {
    let home = profile_home(environment);
    if environment.contains("TROGONAI_AGENT_HOME") && environment.var("TROGONAI_AGENT_HOME").is_none() {
        return Err(InvalidProfileRoot);
    }
    let Some(raw) = environment.var("TROGONAI_AGENT_HOME").filter(|value| !value.is_empty()) else {
        return Ok(home.map(Profile::in_home));
    };
    let root = HomeDirectory::new(raw).ok_or(InvalidProfileRoot)?;
    let spelling = root.as_str().trim_end_matches('/');
    if spelling.is_empty()
        || spelling.chars().any(char::is_control)
        || spelling.split(['/', '\\']).any(|part| part == "." || part == "..")
    {
        return Err(InvalidProfileRoot);
    }
    let path = std::path::Path::new(spelling);
    if path.file_name().is_none() || path.parent().is_none() || home.as_ref().is_some_and(|home| home.as_path() == path)
    {
        return Err(InvalidProfileRoot);
    }
    Ok(Some(Profile::at(path)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MapEnvironment;

    #[test]
    fn selection_never_changes_the_home_answer() {
        let environment = MapEnvironment::new()
            .with("HOME", "/home/ada")
            .with("TROGONAI_AGENT_HOME", "/profiles/work");
        assert_eq!(profile_home(&environment).unwrap().as_str(), "/home/ada");
        assert_eq!(
            selected_profile(&environment).unwrap().unwrap().root(),
            std::path::Path::new("/profiles/work")
        );
        assert_eq!(
            selected_profile(&MapEnvironment::new().with("TROGONAI_AGENT_HOME", "/profiles/work"))
                .unwrap()
                .unwrap()
                .root(),
            std::path::Path::new("/profiles/work")
        );
    }

    #[test]
    fn invalid_explicit_selection_never_uses_the_default() {
        for value in [
            "relative",
            "/",
            "///",
            "/home/ada/",
            "/safe/../other",
            "/safe/./other",
            "/safe/\nother",
        ] {
            let environment = MapEnvironment::new()
                .with("HOME", "/home/ada")
                .with("TROGONAI_AGENT_HOME", value);
            assert_eq!(selected_profile(&environment), Err(InvalidProfileRoot), "{value:?}");
        }
        let environment = MapEnvironment::new()
            .with("HOME", "/home/ada")
            .with("TROGONAI_AGENT_HOME", "");
        assert_eq!(
            selected_profile(&environment).unwrap(),
            Some(Profile::in_home("/home/ada"))
        );
    }
    #[test]
    fn an_opaque_explicit_selection_does_not_look_unset() {
        struct Opaque;
        impl Environment for Opaque {
            fn var(&self, name: &str) -> Option<String> {
                (name == "HOME").then(|| "/home/ada".to_owned())
            }
            fn contains(&self, name: &str) -> bool {
                name == "TROGONAI_AGENT_HOME" || name == "HOME"
            }
        }
        assert_eq!(selected_profile(&Opaque), Err(InvalidProfileRoot));
    }
}
