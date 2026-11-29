//! Reading the process environment.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

mod constants;
use constants::{HOME_VARIABLE, SHELL_VARIABLES, USER_PROFILE_VARIABLE};

/// The shell the environment names, if it names one.
#[must_use]
pub fn shell_path(environment: &dyn Environment) -> Option<String> {
    SHELL_VARIABLES.into_iter().find_map(|name| environment.var(name))
}

/// The home directory the environment names, if it names one.
///
/// A `HOME` that is not a [`HomeDirectory`] is passed over for `USERPROFILE`, as an unset one
/// is.
#[must_use]
pub fn home_directory(environment: &dyn Environment) -> Option<String> {
    profile_home(environment)
        .map(HomeDirectory::into_string)
        .or_else(|| environment.var(USER_PROFILE_VARIABLE))
}

/// The home directory the runtime keeps its own files under, if `HOME` names one.
///
/// Only an absolute `HOME` counts. An empty or relative one is treated as unset, because every
/// profile path is joined onto it and a relative base would put them under whatever directory
/// The runtime happened to start in. A child process still inherits `HOME` as it was, since passing the
/// variable on is not this question.
#[must_use]
pub fn profile_home(environment: &dyn Environment) -> Option<HomeDirectory> {
    environment.var(HOME_VARIABLE).and_then(HomeDirectory::new)
}

/// An absolute home directory, the base every profile path is joined onto.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HomeDirectory(String);

impl HomeDirectory {
    /// A home directory, when `raw` is an absolute path.
    ///
    /// A leading `/` counts on its own: the core also runs as a component on
    /// `wasm32-unknown-unknown`, whose [`Path::is_absolute`] knows no root.
    #[must_use]
    pub fn new(raw: impl Into<String>) -> Option<Self> {
        let raw = raw.into();
        (raw.starts_with('/') || Path::new(&raw).is_absolute()).then_some(Self(raw))
    }

    /// The directory as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The directory as a path.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        Path::new(&self.0)
    }

    /// The directory as owned text.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }

    /// The directory as an owned path.
    #[must_use]
    pub fn into_path_buf(self) -> PathBuf {
        PathBuf::from(self.0)
    }
}

impl AsRef<Path> for HomeDirectory {
    fn as_ref(&self) -> &Path {
        self.as_path()
    }
}

impl fmt::Display for HomeDirectory {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// A source of environment variables.
pub trait Environment: Send + Sync {
    /// The value bound to `name`, if it is bound at all.
    fn var(&self, name: &str) -> Option<String>;

    /// Whether the binding exists, including values the host cannot decode as text.
    fn contains(&self, name: &str) -> bool {
        self.var(name).is_some()
    }

    /// An owned snapshot of every binding, when this environment is available.
    ///
    /// The snapshot is independent of later changes to the source. `None`
    /// distinguishes a host with no environment capability from an available
    /// environment that happens to contain no variables.
    fn snapshot(&self) -> Option<BTreeMap<String, String>> {
        None
    }
}

/// An environment that binds nothing.
///
/// The right default for a sandboxed build: a variable that cannot be read
/// cannot be read stale either.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoEnvironment;

impl Environment for NoEnvironment {
    fn var(&self, _name: &str) -> Option<String> {
        None
    }

    fn snapshot(&self) -> Option<BTreeMap<String, String>> {
        None
    }
}

/// An environment held in memory.
#[derive(Debug, Clone, Default)]
pub struct MapEnvironment {
    variables: BTreeMap<String, String>,
}

impl MapEnvironment {
    /// An environment that binds nothing yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds `name` to `value`, replacing any earlier binding.
    #[must_use]
    pub fn with(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.variables.insert(name.into(), value.into());
        self
    }
}

impl Environment for MapEnvironment {
    fn var(&self, name: &str) -> Option<String> {
        self.variables.get(name).cloned()
    }

    fn snapshot(&self) -> Option<BTreeMap<String, String>> {
        Some(self.variables.clone())
    }
}

impl<K: Into<String>, V: Into<String>> FromIterator<(K, V)> for MapEnvironment {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(bindings: I) -> Self {
        Self {
            variables: bindings
                .into_iter()
                .map(|(name, value)| (name.into(), value.into()))
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests;
