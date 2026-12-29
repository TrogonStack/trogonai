//! The `search-tool` guest serves `grep_files` by default. The `glob` and
//! `candidates` features select `glob_files` and `candidate_files` respectively.
//!
//! `glob_files` has `matches` and `count` modes and answers with the `[glob]`
//! output rendered by `trogonai-harness-workspace`. A search root outside the
//! workspace is searched only when the host admitted it for this call, and its
//! matches are named by their canonical paths.

#![deny(unsafe_code)]

#[cfg(not(feature = "glob"))]
use std::collections::BTreeMap;

use serde_json::Value;
#[cfg(feature = "glob")]
use trogonai_harness_workspace::glob_output::{render_glob_count, render_glob_matches};

#[cfg(feature = "glob")]
use constants::GLOB_INCOMPLETE_NOTE;
#[cfg(not(feature = "glob"))]
use constants::INCOMPLETE_NOTE;

mod constants;

#[allow(
    unsafe_code,
    clippy::result_large_err,
    reason = "wit-bindgen generates the large `CallError` the export contract returns"
)]
mod bindings;

#[allow(clippy::result_large_err, reason = "the export contract's `CallError` is large")]
fn string_field(input: &Value, name: &str) -> Result<Option<String>, bindings::CallError> {
    match input.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(bindings::CallError::InvalidArguments(format!(
            "{name} must be a string"
        ))),
    }
}

/// A match path as the model is shown it: under an approved external root,
/// the root's canonical path joined to the path the host returned.
///
/// The host names a match relative to the admitted id's root, which is the
/// approved directory itself, or the parent of an approved file.
fn shown_under(shown: &str, target_path: &str, relative: &str) -> String {
    let base = if target_path == "." || target_path.is_empty() {
        shown
    } else {
        shown
            .strip_suffix(target_path)
            .and_then(|parent| parent.strip_suffix('/'))
            .unwrap_or(shown)
    };
    match (base, relative) {
        (_, "" | ".") => base.to_owned(),
        ("", _) => relative.to_owned(),
        _ if base.ends_with('/') => format!("{base}{relative}"),
        _ => format!("{base}/{relative}"),
    }
}

#[cfg(not(feature = "glob"))]
fn render(page: &bindings::Page, pattern: &str, mode: Option<bindings::OutputMode>) -> String {
    match mode {
        Some(bindings::OutputMode::Count) => render_count(page, pattern),
        Some(bindings::OutputMode::FilesWithMatches) => render_files(page, pattern),
        Some(bindings::OutputMode::Matches) | None => render_matches(page, pattern),
    }
}

#[cfg(feature = "glob")]
fn render(page: &bindings::Page, pattern: &str, mode: Option<bindings::OutputMode>) -> String {
    let notes = if page.incomplete { GLOB_INCOMPLETE_NOTE } else { "" };
    if mode == Some(bindings::OutputMode::Count) {
        let count = page.counts.map_or(0, |counts| counts.matching_files);
        return render_glob_count(pattern, count as usize, notes, page.incomplete);
    }
    let matches = page.matches.iter().map(bindings::line).collect::<Vec<_>>();
    let truncated = page.next.is_some() || page.window.total as usize > matches.len();
    render_glob_matches(pattern, &matches, truncated, notes)
}

#[cfg(not(feature = "glob"))]
fn render_count(page: &bindings::Page, pattern: &str) -> String {
    let mut out = String::new();
    if page.incomplete {
        out.push_str(INCOMPLETE_NOTE);
    }
    let counts = page.counts.unwrap_or(bindings::MatchCounts {
        matching_lines: 0,
        matching_files: 0,
    });
    let qualifier = if page.incomplete { " (acquired subset)" } else { "" };
    out.push_str(&format!(
        "[grep] count {} matching lines in {} files for {pattern}{qualifier}\n",
        counts.matching_lines, counts.matching_files
    ));
    out
}

#[cfg(not(feature = "glob"))]
fn render_files(page: &bindings::Page, pattern: &str) -> String {
    let mut out = String::new();
    if page.incomplete {
        out.push_str(INCOMPLETE_NOTE);
    }
    let entries = page
        .matches
        .iter()
        .map(|found| format!(" - {}\n", found.path.relative_path))
        .collect::<Vec<_>>();
    write_window(
        &mut out,
        page,
        pattern,
        Listing {
            label: "files with matches for",
            noun: "files",
        },
        &entries,
    );
    out
}

#[cfg(not(feature = "glob"))]
fn render_matches(page: &bindings::Page, pattern: &str) -> String {
    let mut out = String::new();
    if page.incomplete {
        out.push_str(INCOMPLETE_NOTE);
    }
    let entries = match_entries(&page.matches);
    write_window(
        &mut out,
        page,
        pattern,
        Listing {
            label: "matches for",
            noun: "matches",
        },
        &entries,
    );
    out
}

/// One entry per match, each holding the lines shown since the previous one.
///
/// Nearby matches in one file have overlapping context windows. Rendering
/// each window on its own printed a shared line once per window, and printed
/// a match line again as its neighbour's context. As `grep -C` does, the
/// windows of a file's matches are merged: every line appears once, in file
/// order, and a match line appears as a match. Each entry still carries
/// exactly one match, so the count, offset and cursor keep describing
/// matches.
#[cfg(not(feature = "glob"))]
fn match_entries(matches: &[bindings::Match]) -> Vec<String> {
    let mut entries = Vec::with_capacity(matches.len());
    let mut start = 0;
    while start < matches.len() {
        let first = &matches[start];
        // A match without a line has no window to merge, so it stands alone.
        let run = if first.line.is_none() {
            1
        } else {
            matches[start..]
                .iter()
                .take_while(|found| {
                    found.line.is_some()
                        && found.path.workspace_id == first.path.workspace_id
                        && found.path.relative_path == first.path.relative_path
                })
                .count()
        };
        entries.extend(file_entries(&matches[start..start + run]));
        start += run;
    }
    entries
}

/// The entries for consecutive matches in one file, with merged context.
#[cfg(not(feature = "glob"))]
fn file_entries(matches: &[bindings::Match]) -> Vec<String> {
    enum Shown<'a> {
        Hit(&'a bindings::Match),
        Context(&'a str),
    }

    let Some(first) = matches.first() else {
        return Vec::new();
    };
    let path = &first.path.relative_path;
    if first.line.is_none() {
        return vec![hit_line(path, first)];
    }
    let mut lines = BTreeMap::new();
    for found in matches {
        if let Some(line) = found.line {
            lines.insert(line, Shown::Hit(found));
        }
    }
    // A line already present is a match, which outranks being context.
    for context in matches
        .iter()
        .flat_map(|found| found.context_before.iter().chain(&found.context_after))
    {
        lines.entry(context.line).or_insert(Shown::Context(&context.text));
    }

    let mut entries = Vec::with_capacity(matches.len());
    let mut pending = String::new();
    for (line, shown) in lines {
        match shown {
            Shown::Context(text) => pending.push_str(&format!("   {path}:{line}- {text}\n")),
            Shown::Hit(found) => {
                pending.push_str(&hit_line(path, found));
                entries.push(std::mem::take(&mut pending));
            }
        }
    }
    // Context after the last match belongs to its entry.
    if let Some(last) = entries.last_mut() {
        last.push_str(&pending);
    }
    entries
}

#[cfg(not(feature = "glob"))]
fn hit_line(path: &str, found: &bindings::Match) -> String {
    match (found.line, &found.excerpt) {
        (Some(line), Some(text)) => format!(" - {path}:{line}: {text}\n"),
        (Some(line), None) => format!(" - {path}:{line}: \n"),
        (None, _) => format!(" - {path}\n"),
    }
}

#[cfg(not(feature = "glob"))]
struct Listing {
    label: &'static str,
    noun: &'static str,
}

#[cfg(not(feature = "glob"))]
fn write_window(out: &mut String, page: &bindings::Page, pattern: &str, listing: Listing, entries: &[String]) {
    let Listing { label, noun } = listing;
    let start = page.window.start as usize;
    let total = page.window.total as usize;
    let end = start + entries.len();
    if total == 0 {
        out.push_str(&format!("[grep] no {label} {pattern}\n"));
    } else if entries.is_empty() {
        out.push_str(&format!(
            "[grep] no {label} {pattern} at offset {start} ({total} total {noun})\n"
        ));
    } else {
        if start == 0 && end == total {
            out.push_str(&format!("[grep] {} {label} {pattern}\n", entries.len()));
        } else {
            out.push_str(&format!(
                "[grep] {} {label} {pattern} (showing {}-{end} of {total})\n",
                entries.len(),
                start + 1
            ));
        }
        entries.iter().for_each(|entry| out.push_str(entry));
    }
    if end < total {
        out.push_str(&format!("... more {noun} available; use offset {end} to continue"));
        if let Some(cursor) = &page.next {
            out.push_str(&format!(", or pass cursor \"{cursor}\""));
        }
        out.push('\n');
    }
}
