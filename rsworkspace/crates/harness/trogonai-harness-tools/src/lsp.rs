//! What language servers say, as the model reads it, and the `lsp` tool.
//!
//! The tool answers in the terms the model already uses for files: a path
//! relative to the workspace, a one-based line, and the symbol's name as it is
//! written on that line. A guest without file access instead supplies the
//! character column returned by the language server.
//!
//! The same rendering serves two readers: the step that just changed files,
//! which is told only what it introduced and what it fixed, and a model that
//! asked about a file, which is told everything the server says about it now.
//! Both are capped, because a broken build can produce more diagnostics than
//! are worth reading, and both name the files nobody could answer for, because
//! silence about a file is not evidence it is clean.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_contracts::{
    ObservedEntry, PermissionTarget, TargetEntries, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::{
    Diagnostic, DiagnosticsReport, DiagnosticsRequest, DiagnosticsView, FileChange, FileDiagnostics, LanguageServices,
    Location, Navigation, NavigationRequest, Position, Query, Symbol, Unavailable,
};
use trogonai_harness_text::ModelText;
use trogonai_harness_text::mask_secrets;
use trogonai_harness_workspace::{PathScope, ResolveMode, WorkspaceRoot};

use crate::fs::{Fields, UnknownField, locate, refuse, shown, workspace};
use crate::tool_schema::{ObjectSchema, Property, shipped_name};
use wire::{
    DiagnosticOut, FileOut, HoverOut, LocationOut, LocationsOut, ReportOut, SymbolOut, SymbolsOut, UnavailableFileOut,
    UnavailableOut, UnsupportedOut,
};

mod constants;
mod wire;
use constants::{DESCRIPTION, OPERATIONS};
pub use constants::{
    MAX_HOVER_BYTES, MAX_JSON_ITEMS, MAX_LINE_BYTES, MAX_LOCATIONS, MAX_PER_FILE, MAX_PER_REPORT, MAX_REPORT_BYTES,
    MAX_SYMBOLS,
};

/// Which reader a report is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportStyle {
    /// The step that just changed these files: what it introduced, what
    /// persisted, what it fixed.
    AfterStep,
    /// A model that asked: everything the server says now.
    Current,
}

/// The report as the model reads it, or `None` when there is nothing to say.
///
/// Paths under `root` are shown relative to it. A step whose changes
/// introduced nothing, resolved nothing and lost no server says nothing at
/// all, so a clean edit costs the conversation nothing.
#[must_use]
pub fn render_report(report: &DiagnosticsReport, root: Option<&WorkspaceRoot>, style: ReportStyle) -> Option<String> {
    let worth_saying = |file: &FileDiagnostics| match style {
        ReportStyle::AfterStep => !file.listed.is_empty() || file.resolved > 0,
        ReportStyle::Current => true,
    };
    let files: Vec<&FileDiagnostics> = report.files.iter().filter(|file| worth_saying(file)).collect();
    if files.is_empty() && report.unavailable.is_empty() {
        return None;
    }
    let display = |path: &Path| {
        let relative = root.map_or(path, |root| root.relativize(path));
        let text = relative.display().to_string();
        if text.is_empty() { ".".to_owned() } else { text }
    };

    let mut out = String::from(match style {
        ReportStyle::AfterStep => "Language server diagnostics after this step:\n",
        ReportStyle::Current => "Language server diagnostics:\n",
    });
    let mut listed_total = 0usize;
    let mut omitted = 0usize;
    for file in files {
        let _ = writeln!(
            out,
            "{} ({}): {}",
            display(&file.path),
            file.server,
            summary(file, style)
        );
        for (index, diagnostic) in file.listed.iter().enumerate() {
            if index >= MAX_PER_FILE || listed_total >= MAX_PER_REPORT || out.len() >= MAX_REPORT_BYTES {
                omitted += 1;
                continue;
            }
            out.push_str(&line(diagnostic));
            listed_total += 1;
        }
    }
    for (path, reason) in &report.unavailable {
        let _ = writeln!(out, "{}: {}", display(path), reason.label());
    }
    if out.len() > MAX_REPORT_BYTES {
        let cut = trogonai_harness_text::boundary::prefix_by_bytes(&out, MAX_REPORT_BYTES).len();
        out.truncate(cut);
        out.push('\n');
        omitted = omitted.max(1);
    }
    if omitted > 0 {
        let _ = writeln!(out, "and {omitted} more not shown");
    }
    Some(mask_secrets(ModelText::sanitized(out.trim_end()).as_str()).into_string())
}

fn summary(file: &FileDiagnostics, style: ReportStyle) -> String {
    let mut parts = Vec::new();
    let count = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
    match style {
        ReportStyle::AfterStep => {
            if !file.listed.is_empty() {
                parts.push(count(file.listed.len(), "new diagnostic"));
            }
            if file.persisting > 0 {
                parts.push(format!("{} persisting", file.persisting));
            }
            if file.resolved > 0 {
                parts.push(format!("{} resolved", file.resolved));
            }
            if file.without_baseline {
                parts.push("no earlier report to compare".to_owned());
            }
        }
        ReportStyle::Current => {
            parts.push(if file.listed.is_empty() {
                "no diagnostics".to_owned()
            } else {
                count(file.listed.len(), "diagnostic")
            });
        }
    }
    parts.join(", ")
}

fn line(diagnostic: &Diagnostic) -> String {
    let code = diagnostic
        .code
        .as_deref()
        .map_or_else(String::new, |code| format!("[{code}]"));
    let message = diagnostic.message.lines().next().unwrap_or_default();
    format!(
        "  {}{code} {}:{} {message}\n",
        diagnostic.severity.label(),
        diagnostic.start.line,
        diagnostic.start.column
    )
}

/// The `lsp` tool: what a language server says about a file, on request.
pub struct LspTool {
    spec: ToolSpec,
    services: Arc<dyn LanguageServices>,
    deadline: Duration,
    addressing: Addressing,
}

#[derive(Clone, Copy)]
enum Addressing {
    NamedSymbol,
    Position,
}

impl std::fmt::Debug for LspTool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("LspTool").finish_non_exhaustive()
    }
}

impl LspTool {
    /// The tool, answering from `services` and waiting at most `deadline`.
    ///
    /// # Panics
    ///
    /// Never in practice: the shipped name is a valid tool name.
    #[must_use]
    pub fn new(services: Arc<dyn LanguageServices>, deadline: Duration) -> Self {
        Self::with_addressing(services, deadline, Addressing::NamedSymbol)
    }

    /// The guest cannot read source to find a symbol on a line. Accept
    /// positions from document and workspace symbol results directly.
    #[must_use]
    pub fn by_position(services: Arc<dyn LanguageServices>, deadline: Duration) -> Self {
        Self::with_addressing(services, deadline, Addressing::Position)
    }

    fn with_addressing(services: Arc<dyn LanguageServices>, deadline: Duration, addressing: Addressing) -> Self {
        let mut properties = vec![
            ("operation", Property::bare_string().variants(&OPERATIONS)),
            (
                "path",
                Property::string(
                    "The file to ask about, relative to the workspace root. Required for every operation except workspace_symbols.",
                ),
            ),
            (
                "line",
                Property::integer("The one-based line the symbol is on. For definition, references and hover.")
                    .minimum(1),
            ),
        ];
        let description = match addressing {
            Addressing::NamedSymbol => {
                properties.extend([
                    ("symbol", Property::string("The symbol's name exactly as written on that line. For definition, references and hover.")),
                    ("occurrence", Property::integer("Which appearance of the name on the line, counting from 1, when it appears more than once.").minimum(1)),
                ]);
                DESCRIPTION
            }
            Addressing::Position => {
                properties.push((
                    "column",
                    Property::integer("The one-based character column. For definition, references and hover.")
                        .minimum(1),
                ));
                "Ask the configured language server about code. Use diagnostics or document_symbols with a path, or workspace_symbols with a query. For definition, references and hover, pass the path, line and column from a symbol or location."
            }
        };
        properties.extend([
            (
                "query",
                Property::string("The name, or part of it, to search for. For workspace_symbols."),
            ),
            (
                "format",
                Property::string(
                    "text (the default) to read; json for a program to filter, as code mode's lsp.* calls use.",
                )
                .variants(&["text", "json"]),
            ),
        ]);
        Self {
            addressing,
            spec: ToolSpec {
                name: shipped_name("lsp"),
                description: description.into(),
                input_schema: ObjectSchema::closed(properties, vec!["operation"]).to_value(),
                risk: ToolRisk::ReadOnly,
                // A path when the operation names one, the workspace when it
                // searches the whole of it.
                permission_target: PermissionTarget::PathOptionalExisting,
                permission_category: None,
            },
            services,
            deadline,
        }
    }

    async fn diagnostics(
        &self,
        fields: &Fields<'_>,
        context: &ToolContext,
        format: Format,
    ) -> Result<ToolOutcome, ToolError> {
        fields.only(&["operation", "path", "format"], UnknownField::NotAllowed)?;
        let root = workspace(context)?;
        let resolved = resolve(&fields.required_string("path")?, &root, context).await?;
        let path = resolved.as_path().to_path_buf();

        // The file may have changed since the server last saw it, through the
        // shell or anything else that is not a mutation tool; a change with the
        // current text as its previous contents only brings the server up to date.
        if let Ok(current) = context.host.file_system().read_to_string(&path).await {
            self.services
                .changed(FileChange::Modified {
                    path: path.clone(),
                    previous: current,
                })
                .await;
        }
        let paths = [path];
        let report = self
            .services
            .diagnostics(DiagnosticsRequest {
                session: &context.session_id,
                paths: &paths,
                view: DiagnosticsView::Current,
                deadline: self.deadline,
                cancel: &context.cancel,
            })
            .await;
        if format == Format::Json {
            return Ok(ToolOutcome::text(report_json(&report, &root).to_string()));
        }
        let body = render_report(&report, Some(&root), ReportStyle::Current)
            .unwrap_or_else(|| format!("{}: no language server answered", shown(&resolved, &root)));
        Ok(ToolOutcome::text(body))
    }

    async fn navigate(
        &self,
        operation: &str,
        fields: &Fields<'_>,
        context: &ToolContext,
        format: Format,
    ) -> Result<ToolOutcome, ToolError> {
        let root = workspace(context)?;
        let (query, subject) = match operation {
            "workspace_symbols" => {
                fields.only(&["operation", "query", "format"], UnknownField::NotAllowed)?;
                let query = fields.required_string("query")?;
                let subject = format!("matching {query:?}");
                (Query::WorkspaceSymbols { query }, subject)
            }
            "document_symbols" => {
                fields.only(&["operation", "path", "format"], UnknownField::NotAllowed)?;
                let resolved = resolve(&fields.required_string("path")?, &root, context).await?;
                let subject = format!("in {}", shown(&resolved, &root));
                let path = resolved.as_path().to_path_buf();
                (Query::DocumentSymbols { path }, subject)
            }
            _ => {
                let allowed: &[&str] = match self.addressing {
                    Addressing::NamedSymbol => &["operation", "path", "line", "symbol", "occurrence", "format"],
                    Addressing::Position => &["operation", "path", "line", "column", "format"],
                };
                fields.only(allowed, UnknownField::NotAllowed)?;
                let resolved = resolve(&fields.required_string("path")?, &root, context).await?;
                let line = required_line(fields)?;
                let path = resolved.as_path().to_path_buf();
                let shown_path = shown(&resolved, &root);
                let (column, subject) = match self.addressing {
                    Addressing::NamedSymbol => {
                        let symbol = fields.required_string("symbol")?;
                        let occurrence = fields.optional_integer("occurrence", 1, "positive")?;
                        let text = context
                            .host
                            .file_system()
                            .read_to_string(&path)
                            .await
                            .map_err(|error| ToolError::Denied(format!("{shown_path} could not be read: {error}")))?;
                        let column = find_symbol(&text, &shown_path, line, &symbol, occurrence)?;
                        (column, format!("`{symbol}` at {shown_path}:{line}:{column}"))
                    }
                    Addressing::Position => {
                        let column = fields
                            .optional_integer("column", 1, "positive")?
                            .and_then(|column| u32::try_from(column).ok())
                            .ok_or_else(|| {
                                ToolError::InvalidArguments("lsp requires a positive 32-bit column".into())
                            })?;
                        (column, format!("{shown_path}:{line}:{column}"))
                    }
                };
                let position = Position { line, column };
                let query = match operation {
                    "definition" => Query::Definition { path, position },
                    "references" => Query::References {
                        path,
                        position,
                        include_declaration: true,
                    },
                    _ => Query::Hover { path, position },
                };
                (query, subject)
            }
        };
        let navigation = self
            .services
            .navigate(NavigationRequest {
                session: &context.session_id,
                query: &query,
                deadline: self.deadline,
                cancel: &context.cancel,
            })
            .await;
        let limit = match format {
            Format::Text => MAX_LOCATIONS,
            Format::Json => MAX_JSON_ITEMS,
        };
        let lines = source_lines(&navigation, context, limit).await;
        let body = match format {
            Format::Text => render_navigation(&query, &subject, &navigation, Some(&root), &lines),
            Format::Json => navigation_json(&navigation, &root, &lines).to_string(),
        };
        Ok(ToolOutcome::text(body))
    }
}

async fn resolve(
    requested: &str,
    root: &WorkspaceRoot,
    context: &ToolContext,
) -> Result<trogonai_harness_workspace::ResolvedPath, ToolError> {
    locate(
        requested,
        ResolveMode::Existing,
        PathScope::WorkspaceOnly,
        root,
        context,
    )
    .await
    .map_err(refuse)
}

fn required_line(fields: &Fields<'_>) -> Result<u32, ToolError> {
    let line = fields
        .optional_integer("line", 1, "positive")?
        .ok_or_else(|| ToolError::InvalidArguments("lsp field \"line\" is required".to_owned()))?;
    u32::try_from(line).map_err(|_| ToolError::InvalidArguments("lsp field \"line\" is too large".to_owned()))
}

fn is_word(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// The one-based character column where `symbol` is written on `line`.
///
/// A name made of word characters matches only as a whole word, so `parse`
/// is not found inside `parser`. A name written more than once on the line
/// needs `occurrence`; the refusal lists where each one starts, which is what
/// lets the next call pick.
fn find_symbol(
    text: &str,
    shown_path: &str,
    line: u32,
    symbol: &str,
    occurrence: Option<usize>,
) -> Result<u32, ToolError> {
    if symbol.is_empty() {
        return Err(ToolError::InvalidArguments(
            "lsp field \"symbol\" must not be empty".to_owned(),
        ));
    }
    let lines = text.split('\n').count();
    let Some(content) = usize::try_from(line - 1)
        .ok()
        .and_then(|index| text.split('\n').nth(index))
        .map(|found| found.strip_suffix('\r').unwrap_or(found))
    else {
        return Err(ToolError::InvalidArguments(format!(
            "{shown_path} has {lines} lines; line {line} is past the end"
        )));
    };
    let starts_word = symbol.chars().next().is_some_and(is_word);
    let ends_word = symbol.chars().last().is_some_and(is_word);
    let columns: Vec<u32> = content
        .match_indices(symbol)
        .filter(|(at, _)| {
            let before = content[..*at].chars().next_back();
            let after = content[at + symbol.len()..].chars().next();
            !(starts_word && before.is_some_and(is_word) || ends_word && after.is_some_and(is_word))
        })
        .map(|(at, _)| u32::try_from(content[..at].chars().count() + 1).unwrap_or(u32::MAX))
        .collect();
    let quoted = clip(content.trim_end(), MAX_LINE_BYTES);
    match (columns.as_slice(), occurrence) {
        ([], _) => Err(ToolError::InvalidArguments(format!(
            "`{symbol}` is not on {shown_path} line {line}, which reads: {quoted}"
        ))),
        ([only], None) => Ok(*only),
        (found, None) => Err(ToolError::InvalidArguments(format!(
            "`{symbol}` appears {} times on {shown_path} line {line} (columns {}); pass occurrence to pick one",
            found.len(),
            found.iter().map(u32::to_string).collect::<Vec<_>>().join(", ")
        ))),
        (found, Some(wanted)) => found.get(wanted - 1).copied().ok_or_else(|| {
            ToolError::InvalidArguments(format!(
                "`{symbol}` appears {} time{} on {shown_path} line {line}; occurrence {wanted} is not one of them",
                found.len(),
                if found.len() == 1 { "" } else { "s" }
            ))
        }),
    }
}

/// `text`, cut to at most `max_bytes` on a character boundary, with an
/// ellipsis when it was cut.
fn clip(text: &str, max_bytes: usize) -> String {
    let prefix = trogonai_harness_text::boundary::prefix_by_bytes(text, max_bytes);
    if prefix.len() == text.len() {
        text.to_owned()
    } else {
        format!("{prefix}…")
    }
}

/// The text of every line a listed location starts on, read once per file.
async fn source_lines(
    navigation: &Navigation,
    context: &ToolContext,
    limit: usize,
) -> BTreeMap<(PathBuf, u32), String> {
    let wanted: Vec<&Location> = match navigation {
        Navigation::Locations { locations, .. } => locations.iter().take(limit).collect(),
        _ => Vec::new(),
    };
    let mut files: BTreeMap<PathBuf, Option<String>> = BTreeMap::new();
    let mut lines = BTreeMap::new();
    for location in wanted {
        if !files.contains_key(&location.path) {
            let text = context.host.file_system().read_to_string(&location.path).await.ok();
            files.insert(location.path.clone(), text);
        }
        let Some(Some(text)) = files.get(&location.path) else {
            continue;
        };
        let Some(content) = usize::try_from(location.start.line.saturating_sub(1))
            .ok()
            .and_then(|index| text.split('\n').nth(index))
        else {
            continue;
        };
        lines.insert((location.path.clone(), location.start.line), content.trim().to_owned());
    }
    lines
}

/// A navigation answer as the model reads it.
///
/// `subject` names what was asked about in words, and `lines` holds the
/// source line each location starts on, so a reference can be read without
/// opening its file.
#[must_use]
pub fn render_navigation(
    query: &Query,
    subject: &str,
    navigation: &Navigation,
    root: Option<&WorkspaceRoot>,
    lines: &BTreeMap<(PathBuf, u32), String>,
) -> String {
    let display = |path: &Path| {
        let relative = root.map_or(path, |root| root.relativize(path));
        relative.display().to_string()
    };
    let operation = query.operation();
    let mut out = String::new();
    match navigation {
        Navigation::Locations {
            locations,
            outside_workspace,
        } => {
            let what = if operation == "definition" {
                "definition"
            } else {
                "reference"
            };
            if locations.is_empty() {
                let _ = write!(out, "No {what} found for {subject}");
            } else {
                let plural = if locations.len() == 1 { "" } else { "s" };
                let _ = write!(out, "{} {what}{plural} of {subject}:", locations.len());
            }
            for location in locations.iter().take(MAX_LOCATIONS) {
                let _ = write!(
                    out,
                    "\n{}:{}:{}",
                    display(&location.path),
                    location.start.line,
                    location.start.column
                );
                if let Some(line) = lines.get(&(location.path.clone(), location.start.line)) {
                    let _ = write!(out, "  {}", clip(line, MAX_LINE_BYTES));
                }
            }
            if locations.len() > MAX_LOCATIONS {
                let _ = write!(out, "\nand {} more not shown", locations.len() - MAX_LOCATIONS);
            }
            if *outside_workspace > 0 {
                let _ = write!(out, "\n{outside_workspace} outside the workspace not shown");
            }
        }
        Navigation::Hover(text) if text.trim().is_empty() => {
            let _ = write!(out, "The language server has nothing to say about {subject}");
        }
        Navigation::Hover(text) => {
            let shown = trogonai_harness_text::boundary::line_safe_prefix(text, MAX_HOVER_BYTES);
            let _ = write!(out, "{subject}:\n{}", shown.trim_end());
            if shown.len() < text.len() {
                // A cut inside a fence would leave the rest of the reply
                // reading as code.
                if shown.matches("```").count() % 2 == 1 {
                    out.push_str("\n```");
                }
                out.push_str("\n(cut)");
            }
        }
        Navigation::Symbols {
            symbols,
            outside_workspace,
        } => {
            match symbols.len() {
                0 => {
                    let _ = write!(out, "No symbols {subject}");
                }
                1 => {
                    let _ = write!(out, "1 symbol {subject}:");
                }
                n => {
                    let _ = write!(out, "{n} symbols {subject}:");
                }
            }
            let with_path = matches!(query, Query::WorkspaceSymbols { .. });
            for symbol in symbols.iter().take(MAX_SYMBOLS) {
                out.push('\n');
                out.push_str(&symbol_line(symbol, with_path.then(|| display(&symbol.location.path))));
            }
            if symbols.len() > MAX_SYMBOLS {
                let _ = write!(out, "\nand {} more not shown", symbols.len() - MAX_SYMBOLS);
            }
            if *outside_workspace > 0 {
                let _ = write!(out, "\n{outside_workspace} outside the workspace not shown");
            }
        }
        Navigation::Unsupported { server } => {
            let _ = write!(out, "{server} does not support {operation}");
        }
        Navigation::Unavailable(reason) => {
            let place = query.path().map_or_else(|| "workspace".to_owned(), display);
            let _ = write!(out, "{place}: {}", reason.label());
            if matches!(query, Query::WorkspaceSymbols { .. }) && *reason == Unavailable::Starting {
                out.push_str(
                    "; language servers start when a file they handle is first asked about, so ask about a file first",
                );
            }
        }
    }
    mask_secrets(ModelText::sanitized(&out).as_str()).into_string()
}

/// How the answer is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    /// Prose for the model to read.
    Text,
    /// Fields for a program to filter.
    Json,
}

fn format_of(fields: &Fields<'_>) -> Result<Format, ToolError> {
    match fields.optional_typed_string("format")? {
        None | Some("text") => Ok(Format::Text),
        Some("json") => Ok(Format::Json),
        Some(other) => Err(ToolError::InvalidArguments(format!(
            "lsp field \"format\" must be \"text\" or \"json\", not {other:?}"
        ))),
    }
}

/// Text from a server, made safe to hand on: control characters removed and
/// anything that looks like a secret masked, as in every rendered answer.
fn clean(text: &str) -> String {
    mask_secrets(ModelText::sanitized(text).as_str()).into_string()
}

fn relative(path: &Path, root: &WorkspaceRoot) -> String {
    let shown = root.relativize(path).display().to_string();
    if shown.is_empty() {
        ".".to_owned()
    } else {
        clean(&shown)
    }
}

/// A navigation answer as a program reads it.
fn navigation_json(
    navigation: &Navigation,
    root: &WorkspaceRoot,
    lines: &BTreeMap<(PathBuf, u32), String>,
) -> serde_json::Value {
    let truncated = |total: usize| total.saturating_sub(MAX_JSON_ITEMS);
    let value = match navigation {
        Navigation::Locations {
            locations,
            outside_workspace,
        } => serde_json::to_value(LocationsOut {
            locations: locations
                .iter()
                .take(MAX_JSON_ITEMS)
                .map(|location| LocationOut {
                    path: relative(&location.path, root),
                    line: location.start.line,
                    column: location.start.column,
                    end_line: location.end.line,
                    end_column: location.end.column,
                    text: lines
                        .get(&(location.path.clone(), location.start.line))
                        .map(|line| clean(&clip(line, MAX_LINE_BYTES))),
                })
                .collect(),
            truncated: truncated(locations.len()),
            outside_workspace: *outside_workspace,
        }),
        Navigation::Hover(text) => serde_json::to_value(HoverOut {
            hover: clean(trogonai_harness_text::boundary::prefix_by_bytes(
                text,
                4 * MAX_HOVER_BYTES,
            )),
        }),
        Navigation::Symbols {
            symbols,
            outside_workspace,
        } => serde_json::to_value(SymbolsOut {
            symbols: symbols
                .iter()
                .take(MAX_JSON_ITEMS)
                .map(|symbol| SymbolOut {
                    name: clean(&symbol.name),
                    kind: &symbol.kind,
                    container: symbol.container.as_deref().map(clean),
                    path: relative(&symbol.location.path, root),
                    line: symbol.location.start.line,
                    column: symbol.location.start.column,
                })
                .collect(),
            truncated: truncated(symbols.len()),
            outside_workspace: *outside_workspace,
        }),
        Navigation::Unsupported { server } => serde_json::to_value(UnsupportedOut {
            unsupported: clean(server),
        }),
        Navigation::Unavailable(reason) => serde_json::to_value(UnavailableOut {
            unavailable: reason.label(),
        }),
    };
    value.unwrap_or_default()
}

/// A diagnostics report as a program reads it.
fn report_json(report: &DiagnosticsReport, root: &WorkspaceRoot) -> serde_json::Value {
    let files = report
        .files
        .iter()
        .map(|file| FileOut {
            path: relative(&file.path, root),
            server: clean(&file.server),
            diagnostics: file
                .listed
                .iter()
                .take(MAX_JSON_ITEMS)
                .map(|diagnostic| DiagnosticOut {
                    severity: diagnostic.severity.label(),
                    code: diagnostic.code.as_deref().map(clean),
                    line: diagnostic.start.line,
                    column: diagnostic.start.column,
                    message: clean(diagnostic.message.lines().next().unwrap_or_default()),
                })
                .collect(),
            truncated: file.listed.len().saturating_sub(MAX_JSON_ITEMS),
        })
        .collect();
    let unavailable = report
        .unavailable
        .iter()
        .map(|(path, reason)| UnavailableFileOut {
            path: relative(path, root),
            reason: reason.label(),
        })
        .collect();
    serde_json::to_value(ReportOut { files, unavailable }).unwrap_or_default()
}

fn symbol_line(symbol: &Symbol, path: Option<String>) -> String {
    let mut line = format!("  {} {}", symbol.kind, symbol.name);
    if let Some(container) = &symbol.container {
        let _ = write!(line, " (in {container})");
    }
    let start = &symbol.location.start;
    match path {
        Some(path) => {
            let _ = write!(line, "  {path}:{}:{}", start.line, start.column);
        }
        None => {
            let _ = write!(line, "  line {}, column {}", start.line, start.column);
        }
    }
    line
}

#[async_trait(?Send)]
impl Tool for LspTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn target_entries(&self) -> TargetEntries {
        // A file for most operations, the workspace directory for a search.
        TargetEntries::Observed(ObservedEntry::Only)
    }

    fn script_callable(&self) -> bool {
        // It only reads, and a program asking many questions to return one
        // answer is the case code mode exists for.
        true
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let fields = Fields::of("lsp", &arguments)?;
        let operation = fields.required_string("operation")?;
        let format = format_of(&fields)?;
        match operation.as_str() {
            "diagnostics" => self.diagnostics(&fields, context, format).await,
            "definition" | "references" | "hover" | "document_symbols" | "workspace_symbols" => {
                self.navigate(&operation, &fields, context, format).await
            }
            other => Err(ToolError::InvalidArguments(format!(
                "lsp field \"operation\" must be one of {}, not {other:?}",
                OPERATIONS.join(", ")
            ))),
        }
    }
}

#[cfg(test)]
mod tests;
