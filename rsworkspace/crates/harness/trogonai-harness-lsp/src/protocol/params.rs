//! The parameter shapes this client sends, written as types so the wire keys
//! are spelled once.

use serde::Serialize;
use serde_json::Value;

use crate::position::WirePosition;

/// Serializes a parameter shape. These shapes hold only strings, numbers and
/// booleans, so nothing here can fail to serialize.
pub(super) fn to_value<T: Serialize>(params: &T) -> Value {
    serde_json::to_value(params).unwrap_or_default()
}

#[derive(Serialize)]
pub(super) struct Frame<'a, P> {
    pub jsonrpc: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    pub method: &'a str,
    pub params: P,
}

#[derive(Serialize)]
pub(super) struct IdOnly {
    pub id: u64,
}

#[derive(Serialize)]
pub(super) struct Query<'a> {
    pub query: &'a str,
}

#[derive(Serialize)]
pub(super) struct Uri<'a> {
    pub uri: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DocumentOnly<'a> {
    pub text_document: Uri<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DidSave<'a> {
    pub text_document: Uri<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<&'a str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct VersionedDocument<'a> {
    pub uri: &'a str,
    pub version: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DidChange<'a> {
    pub text_document: VersionedDocument<'a>,
    pub content_changes: [ContentChange<'a>; 1],
}

#[derive(Serialize)]
pub(super) struct ContentChange<'a> {
    pub text: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DidOpen<'a> {
    pub text_document: OpenedDocument<'a>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OpenedDocument<'a> {
    pub uri: &'a str,
    pub language_id: &'a str,
    pub version: i64,
    pub text: &'a str,
}

#[derive(Serialize)]
pub(super) struct WatchedChange<'a> {
    pub uri: &'a str,
    #[serde(rename = "type")]
    pub kind: u8,
}

#[derive(Serialize)]
pub(super) struct WatchedChanges<'a> {
    pub changes: [WatchedChange<'a>; 1],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DocumentPosition<'a> {
    pub text_document: Uri<'a>,
    pub position: WirePosition,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct References<'a> {
    pub text_document: Uri<'a>,
    pub position: WirePosition,
    pub context: ReferenceContext,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReferenceContext {
    pub include_declaration: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Initialize<'a> {
    pub process_id: Option<u32>,
    pub client_info: ClientInfo,
    pub root_uri: &'a str,
    pub workspace_folders: [WorkspaceFolder<'a>; 1],
    pub capabilities: ClientCapabilities,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initialization_options: Option<&'a Value>,
}

#[derive(Serialize)]
pub(super) struct ClientInfo {
    pub name: &'static str,
}

#[derive(Serialize)]
pub(super) struct WorkspaceFolder<'a> {
    pub uri: &'a str,
    pub name: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ClientCapabilities {
    pub general: General,
    pub workspace: WorkspaceCapabilities,
    pub text_document: TextDocumentCapabilities,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct General {
    pub position_encodings: [&'static str; 2],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Dynamic {
    pub dynamic_registration: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct WorkspaceCapabilities {
    pub configuration: bool,
    pub workspace_folders: bool,
    pub did_change_watched_files: Dynamic,
    pub symbol: Dynamic,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TextDocumentCapabilities {
    pub synchronization: Synchronization,
    pub publish_diagnostics: PublishDiagnostics,
    pub diagnostic: DiagnosticCapability,
    pub definition: Definition,
    pub references: Dynamic,
    pub hover: Hover,
    pub document_symbol: DocumentSymbol,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Synchronization {
    pub did_save: bool,
    pub dynamic_registration: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PublishDiagnostics {
    pub version_support: bool,
    pub related_information: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DiagnosticCapability {
    pub dynamic_registration: bool,
    pub related_document_support: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Definition {
    pub dynamic_registration: bool,
    pub link_support: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Hover {
    pub dynamic_registration: bool,
    pub content_format: [&'static str; 2],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DocumentSymbol {
    pub dynamic_registration: bool,
    pub hierarchical_document_symbol_support: bool,
}
