//! What the environment asks the trace to do.

use std::path::{Path, PathBuf};

use crate::clock::Clock;
use crate::env::Environment;
use crate::selected_profile;

use super::millis_since_epoch;

mod constants;
pub use constants::{TRACE_LOG_VAR, TRACE_SCOPES_VAR, TRACE_STDERR_VAR, TRACE_VAR};

/// A configured trace path that named no file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{TRACE_LOG_VAR} is set but names no path")]
pub struct InvalidTracePathError;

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
    ) -> Result<Self, InvalidTracePathError> {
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

fn resolve_log_path(workspace_root: &Path, configured: &str) -> Result<PathBuf, InvalidTracePathError> {
    let configured = trim_ascii(configured);
    if configured.is_empty() {
        return Err(InvalidTracePathError);
    }
    let path = Path::new(configured);
    if path.is_absolute() {
        return Ok(path.to_owned());
    }
    Ok(workspace_root.join(path))
}

fn default_log_path(environment: &dyn Environment, clock: &dyn Clock) -> Result<PathBuf, InvalidTracePathError> {
    Ok(
        match selected_profile(environment).map_err(|_| InvalidTracePathError)? {
            Some(profile) => profile.trace_log(),
            None => PathBuf::from(format!("/tmp/trogonai-trace-{}.log", millis_since_epoch(clock))),
        },
    )
}

fn trim_ascii(text: &str) -> &str {
    text.trim_matches(|character| matches!(character, ' ' | '\t' | '\r' | '\n'))
}

#[cfg(test)]
mod tests;
