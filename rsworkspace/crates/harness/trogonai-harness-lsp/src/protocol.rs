//! The handful of Language Server Protocol messages this client sends, and the
//! shapes it reads back.
//!
//! Only what diagnostics and navigation need is modelled. Everything a server sends that is
//! not read here is ignored rather than rejected: servers add fields freely,
//! and a client that refused unknown fields would refuse most of them.

use serde_json::{Map, Value};
use trogonai_harness_host::Severity;

use crate::position::{PositionEncoding, WirePosition};

mod params;
use params::{
    ClientCapabilities, ClientInfo, ContentChange, Definition, DiagnosticCapability, DidChange, DidOpen, DidSave,
    DocumentOnly, DocumentPosition, DocumentSymbol, Dynamic, Frame, General, Hover, IdOnly, Initialize, OpenedDocument,
    PublishDiagnostics, Query, ReferenceContext, References, Synchronization, TextDocumentCapabilities, Uri,
    VersionedDocument, WatchedChange, WatchedChanges, WorkspaceCapabilities, WorkspaceFolder, to_value,
};

/// A request frame.
#[must_use]
pub fn request_frame(id: u64, method: &str, params: &Value) -> String {
    let frame = Frame {
        jsonrpc: "2.0",
        id: Some(id),
        method,
        params,
    };
    serde_json::to_string(&frame).unwrap_or_default()
}

/// A notification frame.
#[must_use]
pub fn notification_frame(method: &str, params: &Value) -> String {
    let frame = Frame {
        jsonrpc: "2.0",
        id: None,
        method,
        params,
    };
    serde_json::to_string(&frame).unwrap_or_default()
}

/// The `initialize` parameters.
///
/// What is advertised is what this client actually does with the answer:
/// pulled and versioned pushed diagnostics, file-change notifications, and
/// UTF-8 positions when the server offers them. Work-done progress is left out
/// on purpose: nothing reads the server's output between requests, and a
/// server told it may report progress fills that output with reports nobody
/// waits for.
#[must_use]
pub fn initialize_params(root_uri: &str, root_name: &str, initialization_options: Option<&Value>) -> Value {
    to_value(&Initialize {
        process_id: None,
        client_info: ClientInfo { name: "trogonai-agent" },
        root_uri,
        workspace_folders: [WorkspaceFolder {
            uri: root_uri,
            name: root_name,
        }],
        capabilities: ClientCapabilities {
            general: General {
                position_encodings: ["utf-8", "utf-16"],
            },
            workspace: WorkspaceCapabilities {
                configuration: true,
                workspace_folders: true,
                did_change_watched_files: Dynamic {
                    dynamic_registration: false,
                },
                symbol: Dynamic {
                    dynamic_registration: false,
                },
            },
            text_document: TextDocumentCapabilities {
                synchronization: Synchronization {
                    did_save: true,
                    dynamic_registration: false,
                },
                publish_diagnostics: PublishDiagnostics {
                    version_support: true,
                    related_information: false,
                },
                diagnostic: DiagnosticCapability {
                    dynamic_registration: false,
                    related_document_support: false,
                },
                definition: Definition {
                    dynamic_registration: false,
                    link_support: true,
                },
                references: Dynamic {
                    dynamic_registration: false,
                },
                hover: Hover {
                    dynamic_registration: false,
                    content_format: ["markdown", "plaintext"],
                },
                document_symbol: DocumentSymbol {
                    dynamic_registration: false,
                    hierarchical_document_symbol_support: true,
                },
            },
        },
        initialization_options,
    })
}

/// What the server said it can do, as far as this client cares.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    /// How the server counts characters within a line.
    pub encoding: PositionEncoding,
    /// Whether diagnostics can be asked for rather than waited for.
    pub pull_diagnostics: bool,
    /// Whether the server wants `didSave`, and whether with the text.
    pub save: Save,
    /// Which navigation requests the server answers.
    pub offers: Offers,
}

/// Which navigation requests a server said it answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct Offers {
    /// `textDocument/definition`.
    pub definition: bool,
    /// `textDocument/references`.
    pub references: bool,
    /// `textDocument/hover`.
    pub hover: bool,
    /// `textDocument/documentSymbol`.
    pub document_symbols: bool,
    /// `workspace/symbol`.
    pub workspace_symbols: bool,
}

/// Whether and how the server wants to hear that a document was saved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Save {
    /// It does not want to hear.
    #[default]
    Never,
    /// It wants to hear, without the text.
    Notify,
    /// It wants to hear, with the text.
    WithText,
}

impl Capabilities {
    /// Reads the capabilities out of an `initialize` result.
    #[must_use]
    pub fn from_initialize_result(result: &Value) -> Self {
        let capabilities = result.get("capabilities");
        let field = |name: &str| capabilities.and_then(|value| value.get(name));
        let encoding = PositionEncoding::from_name(field("positionEncoding").and_then(Value::as_str));
        let pull_diagnostics = field("diagnosticProvider").is_some_and(|value| !value.is_null());
        let save = match field("textDocumentSync").and_then(|sync| sync.get("save")) {
            Some(Value::Bool(true)) => Save::Notify,
            Some(Value::Object(options)) => {
                if options.get("includeText").and_then(Value::as_bool) == Some(true) {
                    Save::WithText
                } else {
                    Save::Notify
                }
            }
            _ => Save::Never,
        };
        // Each provider is `true` or an options object when offered, and
        // `false`, `null` or absent when not.
        let offered = |name: &str| {
            field(name).is_some_and(|value| match value {
                Value::Bool(offered) => *offered,
                Value::Null => false,
                _ => true,
            })
        };
        Self {
            encoding,
            pull_diagnostics,
            save,
            offers: Offers {
                definition: offered("definitionProvider"),
                references: offered("referencesProvider"),
                hover: offered("hoverProvider"),
                document_symbols: offered("documentSymbolProvider"),
                workspace_symbols: offered("workspaceSymbolProvider"),
            },
        }
    }
}

/// `textDocument/didOpen` parameters.
#[must_use]
pub fn did_open(uri: &str, language_id: &str, version: i64, text: &str) -> Value {
    to_value(&DidOpen {
        text_document: OpenedDocument {
            uri,
            language_id,
            version,
            text,
        },
    })
}

/// `textDocument/didChange` parameters, replacing the whole text.
#[must_use]
pub fn did_change(uri: &str, version: i64, text: &str) -> Value {
    to_value(&DidChange {
        text_document: VersionedDocument { uri, version },
        content_changes: [ContentChange { text }],
    })
}

/// `textDocument/didSave` parameters.
#[must_use]
pub fn did_save(uri: &str, text: Option<&str>) -> Value {
    to_value(&DidSave {
        text_document: Uri { uri },
        text,
    })
}

/// `textDocument/didClose` parameters.
#[must_use]
pub fn did_close(uri: &str) -> Value {
    to_value(&DocumentOnly {
        text_document: Uri { uri },
    })
}

/// What happened to a file, as `workspace/didChangeWatchedFiles` numbers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileEvent {
    /// It was created.
    Created = 1,
    /// It changed.
    Changed = 2,
    /// It was deleted.
    Deleted = 3,
}

/// `workspace/didChangeWatchedFiles` parameters.
#[must_use]
pub fn did_change_watched_files(uri: &str, event: FileEvent) -> Value {
    to_value(&WatchedChanges {
        changes: [WatchedChange { uri, kind: event as u8 }],
    })
}

/// `textDocument/diagnostic` parameters.
#[must_use]
pub fn document_diagnostic(uri: &str) -> Value {
    to_value(&DocumentOnly {
        text_document: Uri { uri },
    })
}

/// `TextDocumentPositionParams`, which definition and hover take.
#[must_use]
pub fn text_document_position(uri: &str, position: WirePosition) -> Value {
    to_value(&DocumentPosition {
        text_document: Uri { uri },
        position,
    })
}

/// `textDocument/references` parameters.
#[must_use]
pub fn references(uri: &str, position: WirePosition, include_declaration: bool) -> Value {
    to_value(&References {
        text_document: Uri { uri },
        position,
        context: ReferenceContext { include_declaration },
    })
}

/// `textDocument/documentSymbol` parameters.
#[must_use]
pub fn document_symbol(uri: &str) -> Value {
    to_value(&DocumentOnly {
        text_document: Uri { uri },
    })
}

/// `workspace/symbol` parameters.
#[must_use]
pub fn workspace_symbol(query: &str) -> Value {
    to_value(&Query { query })
}

/// A span of a document, as the server named it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireLocation {
    /// The document.
    pub uri: String,
    /// Where the span starts.
    pub start: WirePosition,
    /// Where it ends.
    pub end: WirePosition,
}

fn parse_range(value: Option<&Value>) -> Option<(WirePosition, WirePosition)> {
    let range = value?;
    Some((parse_position(range.get("start")?)?, parse_position(range.get("end")?)?))
}

fn parse_location(value: &Value) -> Option<WireLocation> {
    // A `LocationLink` points at the target's name with `targetSelectionRange`,
    // and at the whole declaration with `targetRange`; the name is what a
    // reader wants to land on.
    if let Some(uri) = value.get("targetUri").and_then(Value::as_str) {
        let (start, end) =
            parse_range(value.get("targetSelectionRange")).or_else(|| parse_range(value.get("targetRange")))?;
        return Some(WireLocation {
            uri: uri.to_owned(),
            start,
            end,
        });
    }
    let (start, end) = parse_range(value.get("range"))?;
    Some(WireLocation {
        uri: value.get("uri")?.as_str()?.to_owned(),
        start,
        end,
    })
}

/// Reads a definition or references result: `null`, one `Location`, or a list
/// of `Location`s or `LocationLink`s. Malformed entries are skipped.
#[must_use]
pub fn parse_locations(result: &Value) -> Vec<WireLocation> {
    match result {
        Value::Array(items) => items.iter().filter_map(parse_location).collect(),
        Value::Object(_) => parse_location(result).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// Reads a hover result's text, or `None` when the server had nothing to say.
///
/// `contents` is `MarkupContent`, a `MarkedString`, or a list of
/// `MarkedString`s. A `MarkedString` with a language is code, so it keeps a
/// fence naming the language; the parts are joined by blank lines.
#[must_use]
pub fn parse_hover(result: &Value) -> Option<String> {
    fn marked(value: &Value) -> Option<String> {
        match value {
            Value::String(text) => Some(text.clone()),
            Value::Object(object) => {
                let text = object.get("value")?.as_str()?;
                match object.get("language").and_then(Value::as_str) {
                    Some(language) => Some(format!("```{language}\n{text}\n```")),
                    None => Some(text.to_owned()),
                }
            }
            _ => None,
        }
    }
    let contents = result.get("contents")?;
    let parts: Vec<String> = match contents {
        Value::Array(items) => items.iter().filter_map(marked).collect(),
        // `MarkupContent` has a `kind` and a `value`; read as an unlabelled
        // marked string it gives the value as it is.
        other => marked(other).into_iter().collect(),
    };
    let text = parts
        .into_iter()
        .map(|part| part.trim().to_owned())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    (!text.is_empty()).then_some(text)
}

/// A symbol as the server named it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireSymbol {
    /// Its name.
    pub name: String,
    /// What kind of thing it is.
    pub kind: &'static str,
    /// Where its name is.
    pub location: WireLocation,
    /// What it is declared inside.
    pub container: Option<String>,
}

/// The word for an LSP `SymbolKind` number.
#[must_use]
pub const fn symbol_kind(kind: u64) -> &'static str {
    match kind {
        1 => "file",
        2 => "module",
        3 => "namespace",
        4 => "package",
        5 => "class",
        6 => "method",
        7 => "property",
        8 => "field",
        9 => "constructor",
        10 => "enum",
        11 => "interface",
        12 => "function",
        13 => "variable",
        14 => "constant",
        15 => "string",
        16 => "number",
        17 => "boolean",
        18 => "array",
        19 => "object",
        20 => "key",
        21 => "null",
        22 => "enum member",
        23 => "struct",
        24 => "event",
        25 => "operator",
        26 => "type parameter",
        _ => "symbol",
    }
}

fn kind_of(value: &Value) -> &'static str {
    symbol_kind(value.get("kind").and_then(Value::as_u64).unwrap_or(0))
}

/// Reads a `SymbolInformation` or `WorkspaceSymbol`. A workspace symbol may
/// name only its document, in which case it is placed at the document's start.
fn parse_symbol_information(value: &Value) -> Option<WireSymbol> {
    let name = value.get("name")?.as_str()?.to_owned();
    let location = value.get("location")?;
    let location = parse_location(location).or_else(|| {
        Some(WireLocation {
            uri: location.get("uri")?.as_str()?.to_owned(),
            start: WirePosition { line: 0, character: 0 },
            end: WirePosition { line: 0, character: 0 },
        })
    })?;
    Some(WireSymbol {
        name,
        kind: kind_of(value),
        location,
        container: value
            .get("containerName")
            .and_then(Value::as_str)
            .filter(|container| !container.is_empty())
            .map(str::to_owned),
    })
}

fn flatten_document_symbol(value: &Value, uri: &str, container: Option<&str>, into: &mut Vec<WireSymbol>) {
    let Some(name) = value.get("name").and_then(Value::as_str) else {
        return;
    };
    let Some((start, end)) = parse_range(value.get("selectionRange")).or_else(|| parse_range(value.get("range")))
    else {
        return;
    };
    into.push(WireSymbol {
        name: name.to_owned(),
        kind: kind_of(value),
        location: WireLocation {
            uri: uri.to_owned(),
            start,
            end,
        },
        container: container.map(str::to_owned),
    });
    if let Some(children) = value.get("children").and_then(Value::as_array) {
        for child in children {
            flatten_document_symbol(child, uri, Some(name), into);
        }
    }
}

/// Reads a `textDocument/documentSymbol` result for the document `uri`:
/// hierarchical `DocumentSymbol`s, flattened in order with each one's parent
/// as its container, or flat `SymbolInformation`s.
#[must_use]
pub fn parse_document_symbols(result: &Value, uri: &str) -> Vec<WireSymbol> {
    let Some(items) = result.as_array() else {
        return Vec::new();
    };
    let mut symbols = Vec::new();
    for item in items {
        if item.get("location").is_some() {
            symbols.extend(parse_symbol_information(item));
        } else {
            flatten_document_symbol(item, uri, None, &mut symbols);
        }
    }
    symbols
}

/// Reads a `workspace/symbol` result.
#[must_use]
pub fn parse_workspace_symbols(result: &Value) -> Vec<WireSymbol> {
    result
        .as_array()
        .map(|items| items.iter().filter_map(parse_symbol_information).collect())
        .unwrap_or_default()
}

/// `$/cancelRequest` parameters.
#[must_use]
pub fn cancel_request(id: u64) -> Value {
    to_value(&IdOnly { id })
}

/// A diagnostic as the server sent it, before its positions are placed in the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireDiagnostic {
    /// Where it starts.
    pub start: WirePosition,
    /// Where it ends.
    pub end: WirePosition,
    /// How serious it is.
    pub severity: Severity,
    /// The server's code for it.
    pub code: Option<String>,
    /// Which part of the server said it.
    pub source: Option<String>,
    /// What it says.
    pub message: String,
}

/// Reads one diagnostic, or `None` when it has no range or no message.
///
/// A missing severity is read as an error: the protocol leaves it to the
/// client, and a diagnostic that might be an error is safer reported as one.
#[must_use]
pub fn parse_diagnostic(value: &Value) -> Option<WireDiagnostic> {
    let range = value.get("range")?;
    let start = parse_position(range.get("start")?)?;
    let end = parse_position(range.get("end")?)?;
    let message = value.get("message")?.as_str()?.to_owned();
    let severity = match value.get("severity").and_then(Value::as_u64) {
        Some(2) => Severity::Warning,
        Some(3) => Severity::Information,
        Some(4) => Severity::Hint,
        _ => Severity::Error,
    };
    let code = match value.get("code") {
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Number(number)) => Some(number.to_string()),
        _ => None,
    };
    let source = value.get("source").and_then(Value::as_str).map(str::to_owned);
    Some(WireDiagnostic {
        start,
        end,
        severity,
        code,
        source,
        message,
    })
}

fn parse_position(value: &Value) -> Option<WirePosition> {
    Some(WirePosition {
        line: u32::try_from(value.get("line")?.as_u64()?).ok()?,
        character: u32::try_from(value.get("character")?.as_u64()?).ok()?,
    })
}

/// Reads every well-formed diagnostic in a list, skipping the rest.
#[must_use]
pub fn parse_diagnostics(list: Option<&Value>) -> Vec<WireDiagnostic> {
    list.and_then(Value::as_array)
        .map(|items| items.iter().filter_map(parse_diagnostic).collect())
        .unwrap_or_default()
}

/// One `textDocument/publishDiagnostics` notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    /// The document it is about.
    pub uri: String,
    /// The document version it describes, when the server said.
    pub version: Option<i64>,
    /// What it says.
    pub diagnostics: Vec<WireDiagnostic>,
}

/// Reads a `publishDiagnostics` notification's parameters.
#[must_use]
pub fn parse_published(params: Option<&Value>) -> Option<Published> {
    let params = params?;
    Some(Published {
        uri: params.get("uri")?.as_str()?.to_owned(),
        version: params.get("version").and_then(Value::as_i64),
        diagnostics: parse_diagnostics(params.get("diagnostics")),
    })
}

/// A `textDocument/diagnostic` result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PullReport {
    /// The full list.
    Full(Vec<WireDiagnostic>),
    /// Nothing changed since the result the client named.
    Unchanged,
}

/// Reads a `textDocument/diagnostic` result, or `None` for one of neither kind.
#[must_use]
pub fn parse_pull_report(result: &Value) -> Option<PullReport> {
    match result.get("kind")?.as_str()? {
        "full" => Some(PullReport::Full(parse_diagnostics(result.get("items")))),
        "unchanged" => Some(PullReport::Unchanged),
        _ => None,
    }
}

/// The answer to a `workspace/configuration` request.
///
/// Each item names a section; the answer for it is that section of the
/// configured settings, or the whole settings object when it names none, or
/// `null` when there is nothing configured there.
#[must_use]
pub fn configuration_answer(params: Option<&Value>, settings: Option<&Value>) -> Value {
    let items = params
        .and_then(|params| params.get("items"))
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let answers = items
        .iter()
        .map(|item| {
            let Some(settings) = settings else {
                return Value::Null;
            };
            match item.get("section").and_then(Value::as_str) {
                None => settings.clone(),
                Some(section) => section_of(settings, section).cloned().unwrap_or(Value::Null),
            }
        })
        .collect();
    Value::Array(answers)
}

/// A dotted section of a settings object: `rust-analyzer.check` is the `check`
/// member of the `rust-analyzer` member, or a member literally named that way.
fn section_of<'settings>(settings: &'settings Value, section: &str) -> Option<&'settings Value> {
    if let Some(direct) = settings.get(section) {
        return Some(direct);
    }
    section.split('.').try_fold(settings, |value, key| value.get(key))
}

/// The language identifier the protocol expects for a file extension.
///
/// Servers mostly ignore it, but a few route on it, so the common ones are
/// named and anything else passes the extension through.
#[must_use]
pub fn language_id(extension: &str) -> String {
    match extension {
        "rs" => "rust",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "typescriptreact",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "javascriptreact",
        "py" | "pyi" => "python",
        "go" => "go",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => "cpp",
        "rb" => "ruby",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "swift" => "swift",
        "zig" => "zig",
        "lua" => "lua",
        "sh" | "bash" => "shellscript",
        "json" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "md" => "markdown",
        other => other,
    }
    .to_owned()
}

/// An empty JSON object, which several notifications take as their parameters.
#[must_use]
pub fn empty_object() -> Value {
    Value::Object(Map::new())
}

#[cfg(test)]
mod tests;
