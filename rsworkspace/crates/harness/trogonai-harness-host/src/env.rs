//! Reading the process environment.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

/// `COMSPEC` is the Windows answer to `SHELL`, and it is second because a machine with both is
/// a Unix shell running under a Windows environment block, where `SHELL` is the one that will
/// actually run a command.
const SHELL_VARIABLES: [&str; 2] = ["SHELL", "COMSPEC"];

/// The variable that names the user's home directory.
const HOME_VARIABLE: &str = "HOME";

/// The Windows answer to `HOME`, asked second for the same reason as `COMSPEC`.
const USER_PROFILE_VARIABLE: &str = "USERPROFILE";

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
mod tests {
    use super::*;

    #[test]
    fn a_later_binding_replaces_an_earlier_one_for_the_same_name() {
        let environment = MapEnvironment::new()
            .with("TROGONAI_AGENT_TRACE", "0")
            .with("TROGONAI_AGENT_TRACE", "1");
        assert_eq!(environment.var("TROGONAI_AGENT_TRACE").as_deref(), Some("1"));
    }

    #[test]
    fn an_unbound_name_reads_as_unbound_and_not_as_empty() {
        let environment = MapEnvironment::new().with("TROGONAI_AGENT_TRACE", "1");
        assert_eq!(environment.var("TROGONAI_AGENT_TRACE_LOG"), None);
        assert_eq!(NoEnvironment.var("TROGONAI_AGENT_TRACE"), None);
    }

    #[test]
    fn a_snapshot_owns_an_independent_copy_of_every_binding() {
        let environment = MapEnvironment::new()
            .with("PATH", "/original/bin")
            .with("HOME", "/home/trogonai");
        let mut snapshot = environment.snapshot().expect("the map is available");
        snapshot.insert("PATH".to_owned(), "/changed/bin".to_owned());

        assert_eq!(environment.var("PATH").as_deref(), Some("/original/bin"));
        assert_eq!(snapshot.get("HOME").map(String::as_str), Some("/home/trogonai"));
    }

    #[test]
    fn unavailable_and_available_but_empty_environments_are_distinct() {
        assert_eq!(NoEnvironment.snapshot(), None);
        assert_eq!(MapEnvironment::new().snapshot(), Some(BTreeMap::new()));
    }

    #[test]
    fn the_windows_variables_answer_when_the_unix_ones_do_not() {
        let environment = MapEnvironment::new()
            .with("COMSPEC", "C:\\Windows\\system32\\cmd.exe")
            .with("USERPROFILE", "C:\\Users\\dev");
        assert_eq!(
            shell_path(&environment).as_deref(),
            Some("C:\\Windows\\system32\\cmd.exe")
        );
        assert_eq!(home_directory(&environment).as_deref(), Some("C:\\Users\\dev"));
    }

    #[test]
    fn the_unix_variables_win_when_both_are_set() {
        let environment = MapEnvironment::new()
            .with("SHELL", "/bin/zsh")
            .with("COMSPEC", "cmd.exe")
            .with("HOME", "/home/dev")
            .with("USERPROFILE", "C:\\Users\\dev");
        assert_eq!(shell_path(&environment).as_deref(), Some("/bin/zsh"));
        assert_eq!(home_directory(&environment).as_deref(), Some("/home/dev"));
    }

    #[test]
    fn only_an_absolute_home_is_a_profile_home() {
        assert_eq!(profile_home(&NoEnvironment), None);
        for value in ["", "relative/home", "./home", "~"] {
            let environment = MapEnvironment::new().with("HOME", value);
            assert_eq!(profile_home(&environment), None, "HOME={value:?} reads as unset");
            assert_eq!(
                environment.var("HOME").as_deref(),
                Some(value),
                "the raw value is still there for whatever passes it on"
            );
        }

        let environment = MapEnvironment::new().with("HOME", "/Users/example");
        let home = profile_home(&environment).expect("an absolute HOME");
        assert_eq!(home.as_str(), "/Users/example");
        assert_eq!(home.as_path(), Path::new("/Users/example"));
    }

    #[test]
    fn a_relative_home_gives_way_to_the_windows_variable_as_an_unset_one_does() {
        let unset = MapEnvironment::new().with("USERPROFILE", "C:\\Users\\dev");
        let relative = unset.clone().with("HOME", "relative/home");

        assert_eq!(home_directory(&relative), home_directory(&unset));
        assert_eq!(
            home_directory(&MapEnvironment::new().with("HOME", "relative/home")),
            None
        );
    }

    #[test]
    fn an_environment_that_names_neither_shell_nor_home_reads_as_unbound() {
        assert_eq!(shell_path(&MapEnvironment::new()), None);
        assert_eq!(home_directory(&NoEnvironment), None);
    }
}
