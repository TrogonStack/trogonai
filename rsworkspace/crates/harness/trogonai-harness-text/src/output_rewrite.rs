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

mod constants;
use constants::{CARGO_PROGRESS_VERBS, MAX_LISTED_LOCATIONS, MIN_COLLAPSED_RUN, WRITE_CANNOT_FAIL};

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
mod tests;
