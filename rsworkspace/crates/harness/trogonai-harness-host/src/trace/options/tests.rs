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
            Err(InvalidTracePathError),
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
