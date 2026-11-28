//! What the environment asks the trace to do.

use std::path::{Path, PathBuf};

use crate::clock::Clock;
use crate::env::Environment;
use crate::selected_profile;

use super::millis_since_epoch;

/// The variable naming the file the trace is written to.
pub const TRACE_LOG_VAR: &str = "TROGONAI_AGENT_TRACE_LOG";

/// The variable that turns tracing on with a default log location.
pub const TRACE_VAR: &str = "TROGONAI_AGENT_TRACE";

/// The variable that also sends the trace to standard error.
pub const TRACE_STDERR_VAR: &str = "TROGONAI_AGENT_TRACE_STDERR";

/// The variable naming which scopes are recorded.
pub const TRACE_SCOPES_VAR: &str = "TROGONAI_AGENT_TRACE_SCOPES";

/// A configured trace path that named no file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{TRACE_LOG_VAR} is set but names no path")]
pub struct InvalidTracePath;

/// Which scopes a tracer records.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ScopeFilter {
    /// Every scope, which is what an unset `TROGONAI_AGENT_TRACE_SCOPES` means.
    #[default]
    Everything,
    /// Only these scopes, matched whole.
    ///
    /// A filter that lists nothing admits nothing.
    Named(Vec<String>),
}

impl ScopeFilter {
    /// The filter a configured value asks for.
    ///
    /// A value that is blank once trimmed is no filter at all, so every scope is
    /// recorded rather than none.
    #[must_use]
    pub fn configured(value: Option<&str>) -> Self {
        let Some(value) = value else {
            return Self::Everything;
        };
        if trim_ascii(value).is_empty() {
            return Self::Everything;
        }
        Self::Named(
            value
                .split(',')
                .map(trim_ascii)
                .filter(|scope| !scope.is_empty())
                .map(str::to_owned)
                .collect(),
        )
    }

    /// Whether `scope` is one this filter records.
    #[must_use]
    pub fn allows(&self, scope: &str) -> bool {
        match self {
            Self::Everything => true,
            Self::Named(scopes) => scopes.iter().any(|allowed| allowed == scope),
        }
    }
}

/// Everything the environment said about tracing.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TraceOptions {
    log_path: Option<PathBuf>,
    stderr: bool,
    scopes: ScopeFilter,
}

impl TraceOptions {
    /// Options that ask for nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Asks for the trace to be written to `path`.
    #[must_use]
    pub fn with_log_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.log_path = Some(path.into());
        self
    }

    /// Asks for the trace to also reach standard error.
    #[must_use]
    pub fn with_stderr(mut self, stderr: bool) -> Self {
        self.stderr = stderr;
        self
    }

    /// Restricts the trace to `scopes`.
    #[must_use]
    pub fn with_scopes(mut self, scopes: ScopeFilter) -> Self {
        self.scopes = scopes;
        self
    }

    /// What the environment asks for, given where the workspace is.
    ///
    /// `TROGONAI_AGENT_TRACE_LOG` names the file, absolute or relative to the workspace
    /// root. Failing that, a truthy `TROGONAI_AGENT_TRACE` asks for the default location
    /// under the person's profile, or a timestamped file under `/tmp` when there
    /// is no home directory to put a profile in.
    pub fn from_environment(
        environment: &dyn Environment,
        workspace_root: &Path,
        clock: &dyn Clock,
    ) -> Result<Self, InvalidTracePath> {
        let scopes = ScopeFilter::configured(environment.var(TRACE_SCOPES_VAR).as_deref());
        let stderr = is_truthy(environment.var(TRACE_STDERR_VAR).as_deref());
        let options = Self::new().with_stderr(stderr).with_scopes(scopes);

        if let Some(configured) = environment.var(TRACE_LOG_VAR) {
            return Ok(options.with_log_path(resolve_log_path(workspace_root, &configured)?));
        }
        if is_truthy(environment.var(TRACE_VAR).as_deref()) {
            return Ok(options.with_log_path(default_log_path(environment, clock)?));
        }
        Ok(options)
    }

    /// Where the trace is written, when it is written to a file.
    #[must_use]
    pub fn log_path(&self) -> Option<&Path> {
        self.log_path.as_deref()
    }

    /// Whether the trace also reaches standard error.
    #[must_use]
    pub fn stderr(&self) -> bool {
        self.stderr
    }

    /// Which scopes are recorded.
    #[must_use]
    pub fn scopes(&self) -> &ScopeFilter {
        &self.scopes
    }

    /// Whether these options name any destination at all.
    ///
    /// A scope filter on its own does not turn tracing on, which is why the
    /// reference returns from `configureFromEnv` before configuring anything
    /// when only `TROGONAI_AGENT_TRACE_SCOPES` is set.
    #[must_use]
    pub fn names_a_destination(&self) -> bool {
        self.log_path.is_some() || self.stderr
    }
}

fn is_truthy(value: Option<&str>) -> bool {
    let Some(value) = value else {
        return false;
    };
    let value = trim_ascii(value);
    ["1", "true", "yes", "on"]
        .iter()
        .any(|accepted| value.eq_ignore_ascii_case(accepted))
}

fn resolve_log_path(workspace_root: &Path, configured: &str) -> Result<PathBuf, InvalidTracePath> {
    let configured = trim_ascii(configured);
    if configured.is_empty() {
        return Err(InvalidTracePath);
    }
    let path = Path::new(configured);
    if path.is_absolute() {
        return Ok(path.to_owned());
    }
    Ok(workspace_root.join(path))
}

fn default_log_path(environment: &dyn Environment, clock: &dyn Clock) -> Result<PathBuf, InvalidTracePath> {
    Ok(match selected_profile(environment).map_err(|_| InvalidTracePath)? {
        Some(profile) => profile.trace_log(),
        None => PathBuf::from(format!("/tmp/trogonai-trace-{}.log", millis_since_epoch(clock))),
    })
}

fn trim_ascii(text: &str) -> &str {
    text.trim_matches(|character| matches!(character, ' ' | '\t' | '\r' | '\n'))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use crate::env::MapEnvironment;

    use super::*;

    struct FixedClock(SystemTime);

    impl Clock for FixedClock {
        fn now(&self) -> SystemTime {
            self.0
        }

        fn elapsed(&self) -> Duration {
            Duration::ZERO
        }
    }

    fn clock_at(millis: u64) -> FixedClock {
        FixedClock(SystemTime::UNIX_EPOCH + Duration::from_millis(millis))
    }

    #[test]
    fn the_words_the_contract_accepts_as_yes_are_the_only_ones_accepted() {
        for yes in ["1", "true", "YES", "on", " on\t"] {
            assert!(is_truthy(Some(yes)), "{yes} should be truthy");
        }
        for no in ["0", "", " \t\r\n", "enabled", "y"] {
            assert!(!is_truthy(Some(no)), "{no} should not be truthy");
        }
        assert!(!is_truthy(None));
    }

    #[test]
    fn a_relative_trace_path_is_taken_from_the_workspace_root() {
        let workspace = Path::new("/tmp/workspace");
        assert_eq!(
            resolve_log_path(workspace, " \t/tmp/trogonai-absolute-trace.log\n"),
            Ok(PathBuf::from("/tmp/trogonai-absolute-trace.log")),
        );
        assert_eq!(
            resolve_log_path(workspace, "logs/trace.log"),
            Ok(workspace.join("logs/trace.log")),
        );
    }

    #[test]
    fn a_trace_path_that_names_nothing_is_refused_rather_than_guessed_at() {
        for blank in ["", " \t\r\n"] {
            assert_eq!(
                resolve_log_path(Path::new("/tmp/workspace"), blank),
                Err(InvalidTracePath),
            );
        }
    }

    #[test]
    fn an_environment_that_says_nothing_asks_for_no_destination() {
        let options = TraceOptions::from_environment(&MapEnvironment::new(), Path::new("/tmp/workspace"), &clock_at(0))
            .expect("no trace path to be invalid");
        assert!(!options.names_a_destination());
        assert_eq!(options.log_path(), None);
    }

    #[test]
    fn a_scope_filter_alone_does_not_turn_tracing_on() {
        let options = TraceOptions::from_environment(
            &MapEnvironment::new().with(TRACE_SCOPES_VAR, "agent"),
            Path::new("/tmp/workspace"),
            &clock_at(0),
        )
        .expect("no trace path to be invalid");
        assert!(!options.names_a_destination());
        assert_eq!(options.scopes(), &ScopeFilter::Named(vec!["agent".to_owned()]));
    }

    #[test]
    fn asking_for_a_trace_without_naming_a_file_puts_it_under_the_profile() {
        let options = TraceOptions::from_environment(
            &MapEnvironment::new()
                .with(TRACE_VAR, "1")
                .with("HOME", "/tmp/fake-home"),
            Path::new("/tmp/workspace"),
            &clock_at(0),
        )
        .expect("no trace path to be invalid");
        assert_eq!(
            options.log_path(),
            Some(Path::new("/tmp/fake-home/.trogonai-agent/logs/trace.log")),
        );
    }

    #[test]
    fn a_trace_with_no_home_to_write_under_falls_back_to_a_stamped_tmp_file() {
        let options = TraceOptions::from_environment(
            &MapEnvironment::new().with(TRACE_VAR, "yes"),
            Path::new("/tmp/workspace"),
            &clock_at(12_345),
        )
        .expect("no trace path to be invalid");
        assert_eq!(options.log_path(), Some(Path::new("/tmp/trogonai-trace-12345.log")));
    }

    #[test]
    fn a_relative_home_falls_back_to_the_stamped_tmp_file_as_an_unset_one_does() {
        let options = TraceOptions::from_environment(
            &MapEnvironment::new().with(TRACE_VAR, "1").with("HOME", "relative/home"),
            Path::new("/tmp/workspace"),
            &clock_at(12_345),
        )
        .expect("no trace path to be invalid");
        assert_eq!(options.log_path(), Some(Path::new("/tmp/trogonai-trace-12345.log")));
    }

    #[test]
    fn a_named_log_wins_over_the_default_location() {
        let options = TraceOptions::from_environment(
            &MapEnvironment::new()
                .with(TRACE_VAR, "1")
                .with(TRACE_LOG_VAR, "logs/named.log")
                .with(TRACE_STDERR_VAR, "true")
                .with("HOME", "/tmp/fake-home"),
            Path::new("/tmp/workspace"),
            &clock_at(0),
        )
        .expect("no trace path to be invalid");
        assert_eq!(options.log_path(), Some(Path::new("/tmp/workspace/logs/named.log")),);
        assert!(options.stderr());
    }

    #[test]
    fn a_blank_scope_filter_records_everything_and_a_bare_comma_records_nothing() {
        assert_eq!(ScopeFilter::configured(None), ScopeFilter::Everything);
        assert_eq!(ScopeFilter::configured(Some(" \t")), ScopeFilter::Everything);
        assert!(ScopeFilter::Everything.allows("agent"));

        let nothing = ScopeFilter::configured(Some(","));
        assert_eq!(nothing, ScopeFilter::Named(Vec::new()));
        assert!(!nothing.allows("agent"));
        assert!(!nothing.allows(""));
    }

    #[test]
    fn a_scope_filter_matches_a_whole_name_and_ignores_the_spacing_around_it() {
        let filter = ScopeFilter::configured(Some("agent, tool ,"));
        assert_eq!(filter, ScopeFilter::Named(vec!["agent".to_owned(), "tool".to_owned()]),);
        assert!(filter.allows("agent"));
        assert!(filter.allows("tool"));
        assert!(!filter.allows("agents"));
        assert!(!filter.allows("age"));
    }
}
