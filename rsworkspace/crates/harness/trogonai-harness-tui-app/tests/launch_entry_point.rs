//! Every test that launches `trogonai-tui` names the binary through
//! `support/tui_binary.rs` (or `terminal_acceptance::agent_binary`), because
//! that is where a build without the file-tool components fails at once with the
//! reason. A test that names `CARGO_BIN_EXE_trogonai-tui` itself would wait out
//! its screen timeout and report a dead pane instead.
//!
//! Each test that launches it, directly or through a helper, also carries an
//! `ignore` for a build without the components, so such a build skips it.
//!
//! Each test also declares `ignore` at most once: rustc reports a second one as
//! an unused attribute, but only in a build where both conditions hold.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::path::Path;

const NAMES_THE_BINARY: &str = "CARGO_BIN_EXE_trogonai-tui";

/// The calls that return the binary's path, which every launch goes through.
const PATH_CALLS: [&str; 2] = ["tui_binary::path", "agent_binary"];

/// The flags `build.rs` sets in a build without the components.
const COMPONENT_FLAGS: [&str; 3] = [
    "trogonai_missing_tool_components",
    "trogonai_ignore_terminal_tests",
    "trogonai_ignore_herdr_hook_test",
];

/// The shared helpers that launch the binary for the tests that include them.
const SHARED_HELPERS: [&str; 2] = [
    include_str!("../../trogonai-harness-cli/tests/support/pty_harness.rs"),
    include_str!("../../trogonai-harness-cli/tests/support/terminal_acceptance.rs"),
];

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

/// What can follow a name where it is used.
type Followers = &'static [&'static str];

const CALL: Followers = &["("];
/// An associated function, or a literal of the type.
const TYPE_USE: Followers = &["::", " {"];

/// A top-level function or `impl` block, as rustfmt lays it out.
struct Item<'a> {
    name: &'a str,
    used_with: Followers,
    line: usize,
    attributes: Vec<&'a str>,
    body: Vec<&'a str>,
}

impl Item<'_> {
    fn uses(&self, name: &str, used_with: Followers) -> bool {
        self.body.iter().any(|line| {
            line.match_indices(name).any(|(at, _)| {
                // A method, or a longer name that ends the same, is another function.
                let part_of_another = |before: char| before.is_alphanumeric() || before == '_' || before == '.';
                let after = &line[at + name.len()..];
                used_with.iter().any(|follower| after.starts_with(follower)) && !line[..at].ends_with(part_of_another)
            })
        })
    }

    fn is_test(&self) -> bool {
        self.attributes
            .iter()
            .any(|line| line.starts_with("#[test]") || line.starts_with("#[tokio::test"))
    }

    fn is_ignored_without_components(&self) -> bool {
        self.attributes
            .iter()
            .any(|line| COMPONENT_FLAGS.iter().any(|flag| line.contains(flag)))
    }
}

/// The name a line starting a top-level function or `impl` block gives it, and
/// what follows that name where it is used.
fn declared(line: &str) -> Option<(&str, Followers)> {
    let line = line.trim_start_matches("pub ").trim_start_matches("async ");
    if let Some(function) = line.strip_prefix("fn ") {
        return Some((function.split(['(', '<']).next()?, CALL));
    }
    let target = line.strip_prefix("impl")?.trim_end_matches(['{', '}', ' ']);
    Some((target.rsplit(' ').next()?.split('<').next()?, TYPE_USE))
}

fn items(source: &str) -> Vec<Item<'_>> {
    let mut items = Vec::new();
    let mut attributes = Vec::new();
    let mut open: Option<Item<'_>> = None;
    for (index, line) in source.lines().enumerate() {
        if line.trim_start().starts_with("//") {
            continue;
        }
        if let Some(item) = &mut open {
            item.body.push(line);
        } else if let Some((name, used_with)) = declared(line) {
            open = Some(Item {
                name,
                used_with,
                line: index + 1,
                attributes: std::mem::take(&mut attributes),
                body: Vec::new(),
            });
        } else if line == "}" || line.ends_with(';') {
            attributes.clear();
        } else {
            attributes.push(line);
        }
        if line.ends_with('}') && !line.starts_with(' ') {
            items.extend(open.take());
        }
    }
    items
}

/// The lines of `source` that start a test which launches the binary, directly
/// or through other functions, without an `ignore` for missing components.
fn lines_launching_without_an_ignore(source: &str) -> Vec<usize> {
    let own = items(source);
    let shared: Vec<_> = SHARED_HELPERS.into_iter().flat_map(items).collect();
    let mut launching: BTreeSet<_> = PATH_CALLS.map(|name| (name, CALL)).into();
    let mut known = 0;
    while launching.len() > known {
        known = launching.len();
        for item in own.iter().chain(&shared) {
            if launching.iter().any(|(name, used_with)| item.uses(name, used_with)) {
                launching.insert((item.name, item.used_with));
            }
        }
    }
    own.iter()
        .filter(|item| item.is_test() && !item.is_ignored_without_components())
        .filter(|item| launching.contains(&(item.name, item.used_with)))
        .map(|item| item.line)
        .collect()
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

#[test]
fn every_test_that_launches_the_binary_is_ignored_without_the_tool_components() {
    let offenders = offenders(lines_launching_without_an_ignore);
    assert!(
        offenders.is_empty(),
        "mark each test that launches trogonai-tui `#[cfg_attr(trogonai_missing_tool_components, ignore = \"..\")]`, or \
         on `trogonai_ignore_terminal_tests` when it also needs a controlling terminal; found: {offenders:#?}"
    );
}

#[test]
fn a_test_launching_the_binary_without_an_ignore_is_found() {
    let source = r#"struct Held;

impl Held {
    fn start() -> Self {
        run()
    }
}

fn run() -> Held {
    Command::new(tui_binary::path())
}

#[test]
fn direct() {
    Command::new(terminal_acceptance::agent_binary());
}

#[test]
fn through_a_function() {
    run();
}

#[test]
fn through_a_type() {
    let held = Held::start();
}

#[test]
fn through_a_literal() {
    let held = Held { child: None };
}

#[test]
fn through_a_shared_helper() {
    pty_harness::AcceptancePty::start(TEST, &profile, &["tui"]);
}

#[cfg_attr(another_flag, ignore = "x")]
#[test]
fn ignored_on_another_flag() {
    run();
}

#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "x"
)]
#[test]
fn ignored() {
    run();
}

#[test]
fn launching_nothing() {
    // run();
    dry_run();
    other.run();
}
"#;
    assert_eq!(lines_launching_without_an_ignore(source), vec![14, 19, 24, 29, 34, 40]);
}
