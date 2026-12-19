//! A host without `bwrap`, `python3` or a guest tool skips the real-bubblewrap tests visibly, or fails
//! them when `TROGONAI_REQUIRE_BWRAP` asks for bubblewrap (#3210).

use std::path::PathBuf;

mod support;

#[test]
fn a_host_with_bwrap_runs_the_tests() {
    let found = PathBuf::from("/usr/bin/bwrap");
    assert_eq!(support::resolve_bwrap(Some(found.clone()), true), Some(found.clone()));
    assert_eq!(support::resolve_bwrap(Some(found.clone()), false), Some(found));
}

#[test]
fn a_host_without_bwrap_skips_when_nothing_requires_it() {
    assert_eq!(support::resolve_bwrap(None, false), None);
}

#[test]
#[should_panic(expected = "TROGONAI_REQUIRE_BWRAP is set but `bwrap` is not on PATH")]
fn a_host_without_bwrap_fails_when_the_environment_requires_it() {
    support::resolve_bwrap(None, true);
}

#[test]
fn a_host_without_python_skips_when_nothing_requires_it() {
    assert_eq!(support::resolve_tool("python3", None, false), None);
}

#[test]
#[should_panic(expected = "TROGONAI_REQUIRE_BWRAP is set but `python3` is not on PATH")]
fn a_host_without_python_fails_when_the_environment_requires_it() {
    support::resolve_tool("python3", None, true);
}
