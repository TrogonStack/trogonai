//! The JSON a program reads when it asks the `lsp` tool for `format: "json"`.
//!
//! The field order of every struct is the key order of the answer.

use serde::Serialize;

/// One place in a file.
#[derive(Serialize)]
pub(super) struct LocationOut {
    pub(super) path: String,
    pub(super) line: u32,
    pub(super) column: u32,
    pub(super) end_line: u32,
    pub(super) end_column: u32,
    pub(super) text: Option<String>,
}

/// An answer that lists places.
#[derive(Serialize)]
pub(super) struct LocationsOut {
    pub(super) locations: Vec<LocationOut>,
    pub(super) truncated: usize,
    pub(super) outside_workspace: usize,
}

/// An answer that says what a symbol is.
#[derive(Serialize)]
pub(super) struct HoverOut {
    pub(super) hover: String,
}

/// One declared symbol.
#[derive(Serialize)]
pub(super) struct SymbolOut<'a> {
    pub(super) name: String,
    pub(super) kind: &'a str,
    pub(super) container: Option<String>,
    pub(super) path: String,
    pub(super) line: u32,
    pub(super) column: u32,
}

/// An answer that lists symbols.
#[derive(Serialize)]
pub(super) struct SymbolsOut<'a> {
    pub(super) symbols: Vec<SymbolOut<'a>>,
    pub(super) truncated: usize,
    pub(super) outside_workspace: usize,
}

/// An answer saying the server cannot do what was asked.
#[derive(Serialize)]
pub(super) struct UnsupportedOut {
    pub(super) unsupported: String,
}

/// An answer saying why no server answered.
#[derive(Serialize)]
pub(super) struct UnavailableOut<'a> {
    pub(super) unavailable: &'a str,
}

/// One reported diagnostic.
#[derive(Serialize)]
pub(super) struct DiagnosticOut<'a> {
    pub(super) severity: &'a str,
    pub(super) code: Option<String>,
    pub(super) line: u32,
    pub(super) column: u32,
    pub(super) message: String,
}

/// The diagnostics reported for one file.
#[derive(Serialize)]
pub(super) struct FileOut<'a> {
    pub(super) path: String,
    pub(super) server: String,
    pub(super) diagnostics: Vec<DiagnosticOut<'a>>,
    pub(super) truncated: usize,
}

/// A file no server could report on.
#[derive(Serialize)]
pub(super) struct UnavailableFileOut<'a> {
    pub(super) path: String,
    pub(super) reason: &'a str,
}

/// A diagnostics report.
#[derive(Serialize)]
pub(super) struct ReportOut<'a> {
    pub(super) files: Vec<FileOut<'a>>,
    pub(super) unavailable: Vec<UnavailableFileOut<'a>>,
}
