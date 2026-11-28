//! Deterministic rewrites of noisy command output on its way to a model.
//!
//! A build or test run spends most of its output on lines the model does not
//! act on: one line per crate compiled, one line per passing test, and the same
//! warning repeated at every expansion of a macro. Each rule here removes one
//! such kind of line and leaves a bracketed marker saying what it removed and
//! how much, so the model can tell a rewritten result from a short one.
//!
//! The rules are pure functions of the text. The same output rewrites to the
//! same bytes on every request, which keeps provider prompt-cache prefixes
//! stable when history is projected again. No rule removes a failing test, an
//! error, or a line it does not recognize.

use std::fmt::Write as _;

const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

/// A run shorter than this is kept: the marker would save little or nothing.
const MIN_COLLAPSED_RUN: usize = 3;

/// How many locations of a collapsed warning the marker names.
const MAX_LISTED_LOCATIONS: usize = 8;

/// The progress verbs cargo prints, right-aligned, before each unit of work.
///
/// `Adding` is left out on purpose: `cargo add` and a lockfile update report
/// with it which version of a dependency was chosen, which is a result rather
/// than progress.
const CARGO_PROGRESS_VERBS: [&str; 12] = [
    "Compiling",
    "Checking",
    "Downloaded",
    "Downloading",
    "Fresh",
    "Blocking",
    "Updating",
    "Locking",
    "Documenting",
    "Packaging",
    "Verifying",
    "Unpacking",
];

/// One kind of noise a rewrite can remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RewriteRule {
    /// Cargo's per-crate progress lines (`   Compiling foo v1.0.0`).
    BuildProgress,
    /// Runs of passing-test lines from libtest, `unittest -v` and `pytest -v`,
    /// and cargo test targets that ran no tests at all.
    PassingTests,
    /// Rustc warnings whose header repeats an earlier warning's exactly.
    RepeatedWarnings,
}

impl RewriteRule {
    /// Every rule, in the order [`rewrite_command_output`] applies them.
    pub const ALL: [Self; 3] = [Self::BuildProgress, Self::PassingTests, Self::RepeatedWarnings];

    /// A stable name for traces and configuration.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::BuildProgress => "build-progress",
            Self::PassingTests => "passing-tests",
            Self::RepeatedWarnings => "repeated-warnings",
        }
    }
}

/// What one rule removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppliedRewrite {
    /// The rule that fired.
    pub rule: RewriteRule,
    /// How many lines of its input it replaced with markers.
    pub lines_removed: usize,
}

/// Command output after the rules ran, with an account of what each removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewrittenOutput {
    text: String,
    applied: Vec<AppliedRewrite>,
}

impl RewrittenOutput {
    /// The text the model is shown.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The text the model is shown, owned.
    #[must_use]
    pub fn into_text(self) -> String {
        self.text
    }

    /// The rules that changed the text, in the order they ran.
    #[must_use]
    pub fn applied(&self) -> &[AppliedRewrite] {
        &self.applied
    }

    /// Whether any rule changed the text.
    #[must_use]
    pub fn is_rewritten(&self) -> bool {
        !self.applied.is_empty()
    }
}

/// Runs `rules` over `text` in [`RewriteRule::ALL`] order.
///
/// Text no rule recognizes is returned byte for byte, including its line
/// endings and whether it ends in a newline.
#[must_use]
pub fn rewrite_command_output(text: &str, rules: &[RewriteRule]) -> RewrittenOutput {
    let mut current = text.to_owned();
    let mut applied = Vec::new();
    for rule in RewriteRule::ALL {
        if !rules.contains(&rule) {
            continue;
        }
        let lines: Vec<&str> = current.split('\n').collect();
        let outcome = match rule {
            RewriteRule::BuildProgress => build_progress(&lines),
            RewriteRule::PassingTests => passing_tests(&lines),
            RewriteRule::RepeatedWarnings => repeated_warnings(&lines),
        };
        if let Some((next, lines_removed)) = outcome {
            applied.push(AppliedRewrite { rule, lines_removed });
            current = next;
        }
    }
    RewrittenOutput { text: current, applied }
}

fn is_cargo_progress(line: &str) -> bool {
    // Cargo right-aligns its verb, so a progress line always starts indented;
    // an unindented "Compiling ..." is somebody else's text.
    if !line.starts_with(' ') {
        return false;
    }
    let trimmed = line.trim_start();
    CARGO_PROGRESS_VERBS.iter().any(|verb| {
        trimmed
            .strip_prefix(verb)
            .is_some_and(|rest| rest.starts_with(' ') && rest.len() > 1)
    })
}

fn build_progress(lines: &[&str]) -> Option<(String, usize)> {
    let removed = lines.iter().filter(|line| is_cargo_progress(line)).count();
    if removed < MIN_COLLAPSED_RUN {
        return None;
    }
    let mut out = Vec::with_capacity(lines.len() - removed + 1);
    let marker = format!("[cargo: {removed} progress lines omitted]");
    let mut marked = false;
    for line in lines {
        if is_cargo_progress(line) {
            if !marked {
                out.push(marker.as_str());
                marked = true;
            }
            continue;
        }
        out.push(line);
    }
    Some((out.join("\n"), removed))
}

fn is_passing_test(line: &str) -> bool {
    if line.starts_with(char::is_whitespace) {
        return false;
    }
    // libtest prints `test path::name ... ok`; unittest -v prints
    // `test_name (module.Class) ... ok`. Both start with `test` and end the
    // same way, and a failure or an ignored test never ends in ` ... ok`. A
    // script's own `checking disk ... ok` is not a test and is kept.
    if line.ends_with(" ... ok") {
        return line.starts_with("test");
    }
    // pytest -v: `tests/test_x.py::test_y PASSED  [ 40%]`.
    if !line.contains("::") {
        return false;
    }
    let without_progress = match line.rfind(" [") {
        Some(at) if line.ends_with("%]") => line[..at].trim_end(),
        _ => line,
    };
    without_progress.ends_with(" PASSED")
}

/// The length of a cargo target block that ran no tests, if one starts at `at`.
///
/// Cargo prints one for every library, binary and doc-test target of a crate
/// that has none, and a workspace run prints dozens.
fn empty_test_target_len(lines: &[&str], at: usize) -> Option<usize> {
    let header = lines.get(at)?.trim_start();
    if !(header.starts_with("Running ") || header.starts_with("Doc-tests ")) {
        return None;
    }
    let block = lines.get(at + 1..at + 5)?;
    let empty = block[0].is_empty()
        && block[1] == "running 0 tests"
        && block[2].is_empty()
        && block[3].starts_with("test result: ok. 0 passed; 0 failed;");
    if !empty {
        return None;
    }
    // Swallow the blank line cargo prints after the block, when there is one.
    Some(if lines.get(at + 5).is_some_and(|line| line.is_empty()) {
        6
    } else {
        5
    })
}

fn passing_tests(lines: &[&str]) -> Option<(String, usize)> {
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut run: Vec<&str> = Vec::new();
    let mut removed = 0;
    let mut empty_targets = 0;
    let mut empty_marker_at = None;

    let flush = |run: &mut Vec<&str>, out: &mut Vec<String>, removed: &mut usize| {
        if run.len() >= MIN_COLLAPSED_RUN {
            out.push(format!("[{} passing tests omitted]", run.len()));
            *removed += run.len();
        } else {
            out.extend(run.iter().map(|line| (*line).to_owned()));
        }
        run.clear();
    };

    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        if let Some(len) = empty_test_target_len(lines, index) {
            flush(&mut run, &mut out, &mut removed);
            empty_targets += 1;
            removed += len;
            if empty_marker_at.is_none() {
                empty_marker_at = Some(out.len());
                out.push(String::new());
            }
            index += len;
            continue;
        }
        if is_passing_test(line) {
            run.push(line);
        } else {
            flush(&mut run, &mut out, &mut removed);
            out.push(line.to_owned());
        }
        index += 1;
    }
    flush(&mut run, &mut out, &mut removed);

    if let Some(at) = empty_marker_at {
        let noun = if empty_targets == 1 { "target" } else { "targets" };
        out[at] = format!("[{empty_targets} test {noun} that ran 0 tests omitted]");
    }
    (removed > 0).then(|| (out.join("\n"), removed))
}

/// A diagnostic header (`warning: ...`, `error[E0308]: ...`), and whether it is a warning.
fn diagnostic_header(line: &str) -> Option<bool> {
    for (prefix, warning) in [("warning", true), ("error", false)] {
        let Some(rest) = line.strip_prefix(prefix) else {
            continue;
        };
        let rest = match rest.strip_prefix('[') {
            Some(coded) => coded.split_once(']').map_or("", |(_, after)| after),
            None => rest,
        };
        if rest.starts_with(": ") {
            return Some(warning);
        }
    }
    None
}

fn diagnostic_location(line: &str) -> Option<&str> {
    line.trim_start()
        .strip_prefix("--> ")
        .map(|location| location.split_whitespace().next().unwrap_or(location))
}

fn repeated_warnings(lines: &[&str]) -> Option<(String, usize)> {
    // Split into blocks. A diagnostic block runs from its header through the
    // blank line rustc ends every diagnostic with; whatever lies between
    // diagnostics (the build summary, a test run, the program's own output) is
    // a block of its own and is always kept, so collapsing a warning can only
    // remove the warning.
    let mut blocks: Vec<&[&str]> = Vec::new();
    let mut start = 0;
    let mut in_diagnostic = false;
    for (index, line) in lines.iter().enumerate() {
        if diagnostic_header(line).is_some() {
            if index > start {
                blocks.push(&lines[start..index]);
            }
            start = index;
            in_diagnostic = true;
        } else if in_diagnostic && line.is_empty() {
            blocks.push(&lines[start..=index]);
            start = index + 1;
            in_diagnostic = false;
        }
    }
    if start < lines.len() {
        blocks.push(&lines[start..]);
    }

    // A warning collapses only when it has a location to report in its place;
    // a summary such as "warning: `crate` generated 3 warnings" has none.
    let collapsible = |block: &[&str]| {
        diagnostic_header(block[0]) == Some(true) && block.iter().any(|line| diagnostic_location(line).is_some())
    };

    let mut first_of: Vec<(&str, usize)> = Vec::new();
    let mut repeats: Vec<Vec<&str>> = vec![Vec::new(); blocks.len()];
    let mut dropped = vec![false; blocks.len()];
    let mut removed = 0;
    for (index, block) in blocks.iter().enumerate() {
        if !collapsible(block) {
            continue;
        }
        match first_of.iter().find(|(header, _)| *header == block[0]) {
            Some(&(_, first)) => {
                let location = block
                    .iter()
                    .find_map(|line| diagnostic_location(line))
                    .unwrap_or_default();
                repeats[first].push(location);
                dropped[index] = true;
                removed += block.len();
            }
            None => first_of.push((block[0], index)),
        }
    }
    if removed == 0 {
        return None;
    }

    let mut out: Vec<String> = Vec::with_capacity(lines.len() - removed);
    for (index, block) in blocks.iter().enumerate() {
        if dropped[index] {
            continue;
        }
        out.extend(block.iter().map(|line| (*line).to_owned()));
        if !repeats[index].is_empty() {
            let marker = repeat_marker(&repeats[index]);
            // Keep the marker inside the block, before the blank line that ends it.
            if out.last().is_some_and(String::is_empty) {
                out.insert(out.len() - 1, marker);
            } else {
                out.push(marker);
            }
        }
    }
    Some((out.join("\n"), removed))
}

fn repeat_marker(locations: &[&str]) -> String {
    let mut distinct: Vec<(&str, usize)> = Vec::new();
    for location in locations {
        match distinct.iter_mut().find(|(seen, _)| seen == location) {
            Some((_, count)) => *count += 1,
            None => distinct.push((location, 1)),
        }
    }
    let mut marker = format!("[{} more identical warnings at: ", locations.len());
    for (index, (location, count)) in distinct.iter().take(MAX_LISTED_LOCATIONS).enumerate() {
        if index > 0 {
            marker.push_str(", ");
        }
        marker.push_str(location);
        if *count > 1 {
            write!(marker, " (x{count})").expect(WRITE_CANNOT_FAIL);
        }
    }
    if distinct.len() > MAX_LISTED_LOCATIONS {
        write!(marker, ", +{} more", distinct.len() - MAX_LISTED_LOCATIONS).expect(WRITE_CANNOT_FAIL);
    }
    marker.push(']');
    marker
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(text: &str) -> RewrittenOutput {
        rewrite_command_output(text, &RewriteRule::ALL)
    }

    #[test]
    fn output_no_rule_recognizes_is_returned_byte_for_byte() {
        for text in [
            "",
            "\n",
            "hello\r\nworld\r\n",
            "test a ... ok\ntest b ... ok\n",
            "   Compiling one v1.0.0\n",
            "no trailing newline",
        ] {
            let rewritten = all(text);
            assert_eq!(rewritten.text(), text);
            assert!(!rewritten.is_rewritten());
        }
    }

    #[test]
    fn cargo_progress_lines_collapse_into_one_marker_where_they_began() {
        let text = "warning: manifest note\n   Compiling a v1.0.0\n   Compiling b v1.0.0\n    Checking c v0.1.0 (/w/c)\n    Finished `test` profile in 2.1s\n     Running unittests src/lib.rs (target/debug/deps/c-1)\n";
        let rewritten = all(text);
        assert_eq!(
            rewritten.text(),
            "warning: manifest note\n[cargo: 3 progress lines omitted]\n    Finished `test` profile in 2.1s\n     Running unittests src/lib.rs (target/debug/deps/c-1)\n"
        );
        assert_eq!(
            rewritten.applied(),
            &[AppliedRewrite {
                rule: RewriteRule::BuildProgress,
                lines_removed: 3
            }]
        );
    }

    #[test]
    fn an_unindented_compiling_line_is_not_cargo_progress() {
        let text = "Compiling a\nCompiling b\nCompiling c\n";
        assert_eq!(all(text).text(), text);
    }

    #[test]
    fn passing_libtest_lines_collapse_but_failures_and_the_summary_stay() {
        let text = "running 5 tests\ntest a::one ... ok\ntest a::two ... ok\ntest a::three ... ok\ntest a::four ... FAILED\ntest a::five ... ignored\n\nfailures:\n\n---- a::four stdout ----\nassertion failed\n\ntest result: FAILED. 3 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s\n";
        let rewritten = all(text);
        assert_eq!(
            rewritten.text(),
            "running 5 tests\n[3 passing tests omitted]\ntest a::four ... FAILED\ntest a::five ... ignored\n\nfailures:\n\n---- a::four stdout ----\nassertion failed\n\ntest result: FAILED. 3 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
        );
    }

    #[test]
    fn passing_tests_on_either_side_of_a_failure_are_counted_separately() {
        let text = "test a ... ok\ntest b ... ok\ntest c ... ok\ntest d ... FAILED\ntest e ... ok\ntest f ... ok\ntest g ... ok";
        assert_eq!(
            all(text).text(),
            "[3 passing tests omitted]\ntest d ... FAILED\n[3 passing tests omitted]"
        );
    }

    #[test]
    fn unittest_and_pytest_passing_lines_are_recognized() {
        let unittest = "test_empty (test_pagination.PageCountTest) ... ok\ntest_exact (test_pagination.PageCountTest) ... ok\ntest_rest (test_pagination.PageCountTest) ... ok\n\n----------------------------------------------------------------------\nRan 3 tests in 0.000s\n\nOK\n";
        assert_eq!(
            all(unittest).text(),
            "[3 passing tests omitted]\n\n----------------------------------------------------------------------\nRan 3 tests in 0.000s\n\nOK\n"
        );
        let pytest = "tests/test_x.py::test_a PASSED  [ 33%]\ntests/test_x.py::test_b PASSED  [ 66%]\ntests/test_x.py::test_c PASSED [100%]\n";
        assert_eq!(all(pytest).text(), "[3 passing tests omitted]\n");
    }

    #[test]
    fn cargo_targets_that_ran_no_tests_are_counted_in_one_marker() {
        let text = "     Running unittests src/main.rs (target/debug/deps/x-1)\n\nrunning 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n\n     Running tests/real.rs (target/debug/deps/real-2)\n\nrunning 1 test\ntest works ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n\n   Doc-tests x\n\nrunning 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n\n";
        let rewritten = all(text);
        assert_eq!(
            rewritten.text(),
            "[2 test targets that ran 0 tests omitted]\n     Running tests/real.rs (target/debug/deps/real-2)\n\nrunning 1 test\ntest works ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n\n"
        );
    }

    const WARNING_RUN: &str = "warning: unused variable: `x`\n  --> src/lib.rs:27:26\n   |\n27 | fn a() { let x = 1; }\n   |              ^ help: prefix it with an underscore: `_x`\n\nwarning: unused variable: `x`\n  --> src/lib.rs:28:26\n   |\n28 | fn b() { let x = 1; }\n   |              ^\n\nwarning: unused variable: `x`\n  --> src/lib.rs:28:26\n   |\n28 | fn b() { let x = 1; }\n   |              ^\n\nerror[E0308]: mismatched types\n  --> src/lib.rs:35:42\n   |\n35 | let s: String = 5;\n   |                 ^ expected `String`, found integer\n\nwarning: `crate` (lib) generated 3 warnings\nerror: could not compile `crate` (lib) due to 1 previous error; 3 warnings emitted\n";

    #[test]
    fn a_repeated_warning_is_kept_once_with_the_places_it_repeated() {
        let rewritten = all(WARNING_RUN);
        assert_eq!(
            rewritten.text(),
            "warning: unused variable: `x`\n  --> src/lib.rs:27:26\n   |\n27 | fn a() { let x = 1; }\n   |              ^ help: prefix it with an underscore: `_x`\n[2 more identical warnings at: src/lib.rs:28:26 (x2)]\n\nerror[E0308]: mismatched types\n  --> src/lib.rs:35:42\n   |\n35 | let s: String = 5;\n   |                 ^ expected `String`, found integer\n\nwarning: `crate` (lib) generated 3 warnings\nerror: could not compile `crate` (lib) due to 1 previous error; 3 warnings emitted\n"
        );
        assert_eq!(
            rewritten.applied(),
            &[AppliedRewrite {
                rule: RewriteRule::RepeatedWarnings,
                lines_removed: 12
            }]
        );
    }

    #[test]
    fn a_collapsed_warning_takes_only_its_own_lines_with_it() {
        // Cargo prints the build summary and the program's own output after
        // the last warning, with no diagnostic header in between.
        let text = "warning: unused variable: `x`\n --> src/a.rs:1:1\n\nwarning: unused variable: `x`\n --> src/a.rs:2:1\n\n    Finished `dev` profile in 0.1s\n     Running `target/debug/app`\nprogram output line\n";
        assert_eq!(
            all(text).text(),
            "warning: unused variable: `x`\n --> src/a.rs:1:1\n[1 more identical warnings at: src/a.rs:2:1]\n\n    Finished `dev` profile in 0.1s\n     Running `target/debug/app`\nprogram output line\n"
        );
    }

    #[test]
    fn the_dependencies_cargo_add_reports_are_not_progress() {
        let text = "    Updating crates.io index\n      Adding serde v1.0.210 to dependencies\n      Adding tokio v1.41.0 to dependencies\n      Adding anyhow v1.0.93 to dependencies\n";
        assert_eq!(all(text).text(), text);
    }

    #[test]
    fn lines_ending_in_ok_that_are_not_tests_are_kept() {
        let text = "checking disk ... ok\nchecking network ... ok\nchecking memory ... ok\n";
        assert_eq!(all(text).text(), text);
    }

    #[test]
    fn repeated_errors_are_never_collapsed() {
        let text = "error[E0425]: cannot find value `y`\n --> src/a.rs:1:1\n\nerror[E0425]: cannot find value `y`\n --> src/a.rs:2:1\n\nerror[E0425]: cannot find value `y`\n --> src/a.rs:3:1\n";
        assert_eq!(all(text).text(), text);
    }

    #[test]
    fn warnings_with_different_messages_are_all_kept() {
        let text = "warning: unused variable: `x`\n --> a.rs:1:1\n\nwarning: unused variable: `y`\n --> a.rs:2:1\n";
        assert_eq!(all(text).text(), text);
    }

    #[test]
    fn only_the_selected_rules_run() {
        let text =
            "   Compiling a v1\n   Compiling b v1\n   Compiling c v1\ntest a ... ok\ntest b ... ok\ntest c ... ok\n";
        let rewritten = rewrite_command_output(text, &[RewriteRule::PassingTests]);
        assert_eq!(
            rewritten.text(),
            "   Compiling a v1\n   Compiling b v1\n   Compiling c v1\n[3 passing tests omitted]\n"
        );
        assert_eq!(rewrite_command_output(text, &[]).text(), text);
    }

    #[test]
    fn rewriting_is_idempotent_so_history_projects_to_the_same_bytes_every_request() {
        let text = format!(
            "   Compiling a v1\n   Compiling b v1\n   Compiling c v1\ntest a ... ok\ntest b ... ok\ntest c ... ok\n{WARNING_RUN}"
        );
        let once = all(&text).into_text();
        let twice = all(&once);
        assert_eq!(twice.text(), once);
        assert!(!twice.is_rewritten());
    }
}
