//! Every test that launches `trogonai-tui` names the binary through
//! `support/tui_binary.rs` (or `terminal_acceptance::agent_binary`), because
//! that is where a build without the file-tool components fails at once with the
//! reason. A test that names `CARGO_BIN_EXE_trogonai-tui` itself would wait out
//! its screen timeout and report a dead pane instead.
//!
//! Each test also declares `ignore` at most once: rustc reports a second one as
//! an unused attribute, but only in a build where both conditions hold.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::Path;

const NAMES_THE_BINARY: &str = "CARGO_BIN_EXE_trogonai-tui";

/// The lines of `source` that name the binary outside a comment.
fn lines_naming_the_binary(source: &str) -> Vec<usize> {
    source
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim_start().starts_with("//") && line.contains(NAMES_THE_BINARY))
        .map(|(index, _)| index + 1)
        .collect()
}

/// The lines of `source` that start a function carrying more than one `ignore`
/// attribute.
fn lines_ignored_twice(source: &str) -> Vec<usize> {
    let mut ignores = 0;
    let mut offenders = Vec::new();
    for (index, line) in source.lines().enumerate() {
        let line = line.trim_start();
        if line.starts_with("fn ") || line.starts_with("async fn ") {
            if ignores > 1 {
                offenders.push(index + 1);
            }
            ignores = 0;
        } else if line.starts_with("ignore = ")
            || line.starts_with("#[ignore")
            || (line.starts_with("#[cfg_attr(") && line.contains(", ignore"))
        {
            ignores += 1;
        }
    }
    offenders
}

/// The `file:line` of every line `find` reports in this crate's test files. This
/// file is left out because its samples would match.
fn offenders(find: fn(&str) -> Vec<usize>) -> Vec<String> {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut offenders = Vec::new();
    for entry in std::fs::read_dir(&tests).expect("the tests directory is readable") {
        let path = entry.expect("a directory entry").path();
        if path.extension().is_none_or(|extension| extension != "rs")
            || path.file_name() == Some("launch_entry_point.rs".as_ref())
        {
            continue;
        }
        let source = std::fs::read_to_string(&path).expect("a test file is readable");
        for line in find(&source) {
            offenders.push(format!("{}:{line}", path.display()));
        }
    }
    offenders
}

#[test]
fn every_test_file_names_the_binary_through_the_guarded_entry_point() {
    let offenders = offenders(lines_naming_the_binary);
    assert!(
        offenders.is_empty(),
        "name the binary with `tui_binary::path()` (`#[path = \"support/tui_binary.rs\"] mod tui_binary;`), not \
         `env!(\"{NAMES_THE_BINARY}\")`, so a build without the file-tool components fails with the reason; found: {offenders:#?}"
    );
}

#[test]
fn a_line_naming_the_binary_is_found_unless_it_is_a_comment() {
    let source = "// env!(\"CARGO_BIN_EXE_trogonai-tui\")\nlet a = env!(\"CARGO_BIN_EXE_trogonai-tui\");\n    //! CARGO_BIN_EXE_trogonai-tui\nlet b = 1;";
    assert_eq!(lines_naming_the_binary(source), vec![2]);
}

#[test]
fn no_test_declares_ignore_twice() {
    let offenders = offenders(lines_ignored_twice);
    assert!(
        offenders.is_empty(),
        "give each test one `ignore`, on a flag `build.rs` computes (`trogonai_ignore_terminal_tests` covers a \
         skipped terminal and missing tool components); found: {offenders:#?}"
    );
}

#[test]
fn a_test_declaring_ignore_twice_is_found() {
    let source = "#[cfg_attr(a, ignore = \"x\")]\n#[test]\n#[cfg_attr(\n    b,\n    ignore = \"y\"\n)]\nfn twice() {}\n#[cfg_attr(a, ignore = \"x\")]\n#[test]\nfn once() {}\n#[test]\n#[ignore]\nfn plain() {}";
    assert_eq!(lines_ignored_twice(source), vec![7]);
}
