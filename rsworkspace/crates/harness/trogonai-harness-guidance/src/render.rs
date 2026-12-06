//! How a [`Report`] reads in a terminal and in JSON.
//!
//! The text form puts `path:line:column:` first, which is what editors and
//! CI annotators already parse.

use std::fmt::Write as _;

use serde_json::{Map, Value};

use crate::check::{Report, Severity};
use crate::constants::WRITE_CANNOT_FAIL;
use crate::scan::DocumentKind;

/// One line per finding, an indented hint under each, and a summary.
#[must_use]
pub fn text(report: &Report) -> String {
    let mut out = String::new();
    for finding in &report.findings {
        writeln!(
            out,
            "{}:{}:{}: {}[{}]: {}",
            finding.path.display(),
            finding.at.line,
            finding.at.column,
            finding.severity().as_str(),
            finding.code.as_str(),
            finding.message
        )
        .expect(WRITE_CANNOT_FAIL);
        if let Some(hint) = &finding.hint {
            writeln!(out, "  hint: {hint}").expect(WRITE_CANNOT_FAIL);
        }
    }
    if !report.findings.is_empty() {
        out.push('\n');
    }
    out.push_str(&summary(report));
    out.push('\n');
    out
}

/// "3 files checked: 1 error, 2 warnings. Instructions cost about 1200 tokens per turn."
#[must_use]
pub fn summary(report: &Report) -> String {
    let errors = report.count(Severity::Error);
    let warnings = report.count(Severity::Warning);
    let instruction_tokens: u64 = report
        .documents
        .iter()
        .filter(|d| d.kind == DocumentKind::Instructions)
        .map(|d| d.estimated_tokens)
        .sum();
    let files = report.documents.len();
    format!(
        "{files} {} checked: {errors} {}, {warnings} {}. AGENTS.md files hold about {instruction_tokens} tokens; a turn loads the ones on its path.",
        plural(files, "file", "files"),
        plural(errors, "error", "errors"),
        plural(warnings, "warning", "warnings"),
    )
}

const fn plural(n: usize, one: &'static str, many: &'static str) -> &'static str {
    if n == 1 { one } else { many }
}

/// The whole report as one JSON object.
#[must_use]
pub fn json(report: &Report) -> Value {
    let documents = report
        .documents
        .iter()
        .map(|d| {
            let mut entry = Map::new();
            entry.insert("path".into(), Value::from(d.path.display().to_string()));
            entry.insert("kind".into(), Value::from(d.kind.as_str()));
            entry.insert("bytes".into(), Value::from(d.bytes));
            entry.insert("estimated_tokens".into(), Value::from(d.estimated_tokens));
            Value::Object(entry)
        })
        .collect::<Vec<_>>();
    let findings = report
        .findings
        .iter()
        .map(|f| {
            let mut entry = Map::new();
            entry.insert("path".into(), Value::from(f.path.display().to_string()));
            entry.insert("line".into(), Value::from(f.at.line));
            entry.insert("column".into(), Value::from(f.at.column));
            entry.insert("severity".into(), Value::from(f.severity().as_str()));
            entry.insert("code".into(), Value::from(f.code.as_str()));
            entry.insert("message".into(), Value::from(f.message.as_str()));
            entry.insert("hint".into(), Value::from(f.hint.clone()));
            Value::Object(entry)
        })
        .collect::<Vec<_>>();
    let mut out = Map::new();
    out.insert("documents".into(), Value::Array(documents));
    out.insert("findings".into(), Value::Array(findings));
    out.insert("errors".into(), Value::from(report.count(Severity::Error)));
    out.insert("warnings".into(), Value::from(report.count(Severity::Warning)));
    Value::Object(out)
}

#[cfg(test)]
#[path = "render_tests.rs"]
mod tests;
