//! Remembers the MCP identity each exposed tool name had when an ACP session
//! called it, so `session/load` replays those calls with their server,
//! original tool, and title.

use std::collections::BTreeMap;

use trogonai_harness_mcp::server_runtime::catalog_snapshot::SnapshotTool;
use trogonai_harness_session::child_store::{ChildStoreError, ManagedChildKind, ManagedName, SessionChildCapability};
use trogonai_harness_text::prefix_by_bytes;

mod constants;
use constants::{FILE_NAME, MAX_TITLE_BYTES};
pub use constants::{MAX_BYTES, MAX_ENTRIES};

/// The MCP server and tool a session's exposed tool name resolved to, with
/// the server's own display title when it offered a usable one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolIdentity {
    /// The MCP server that publishes the tool.
    pub server: String,
    /// The tool's name on its server, before the runtime exposes it to the model.
    pub tool: String,
    /// The server's display title, when it declared a usable one.
    pub title: Option<String>,
}

impl ToolIdentity {
    /// The identity a live catalog gives a published tool, never parsed out
    /// of the exposed name.
    #[must_use]
    pub fn published(server: &str, tool: &SnapshotTool) -> Self {
        let title = tool
            .title
            .as_deref()
            .and_then(usable_display_title)
            .or_else(|| annotations_title(tool.annotations_json.as_deref()?));
        Self {
            server: server.to_owned(),
            tool: tool.original_name.clone(),
            title,
        }
    }

    fn to_json(&self) -> serde_json::Value {
        let mut object = serde_json::Map::new();
        object.insert("server".to_owned(), serde_json::Value::String(self.server.clone()));
        object.insert("tool".to_owned(), serde_json::Value::String(self.tool.clone()));
        if let Some(title) = &self.title {
            object.insert("title".to_owned(), serde_json::Value::String(title.clone()));
        }
        serde_json::Value::Object(object)
    }
}

/// Why a stored tool identity record could not be read back.
#[derive(Debug, thiserror::Error)]
pub enum RecordLoadError {
    /// The branch could not be reached.
    #[error(transparent)]
    ChildStore(#[from] ChildStoreError),
    /// What was stored was not a valid record.
    #[error("tool identity record is not valid JSON")]
    Invalid,
}

/// Why `remember` would not store an identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RememberError {
    /// The record is already at [`MAX_ENTRIES`] and `name` is not one of its
    /// existing names.
    #[error("tool identity record is full")]
    RecordFull,
}

/// The bounded, append-mostly record of MCP tool identity an ACP session
/// keeps so a replay can label a call the live catalog has not resolved yet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Record {
    entries: BTreeMap<String, ToolIdentity>,
    unsaved: bool,
}

/// The serialized record a session still owes its store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsavedRecord(String);

impl UnsavedRecord {
    /// Writes the record through `capability`. A failed write keeps the
    /// identity in memory only, which costs replay detail and nothing else.
    pub async fn persist(self, capability: &mut SessionChildCapability) {
        let file_name = ManagedName::new(FILE_NAME).expect("a valid managed name");
        let _ = capability
            .atomic_replace(ManagedChildKind::ClientContext, &file_name, self.0.as_bytes())
            .await;
    }
}

impl Record {
    /// A record with no entries.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How many names this record carries identity for.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether this record carries no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The identity recorded for `name`, when this record has one.
    #[must_use]
    pub fn lookup(&self, name: &str) -> Option<&ToolIdentity> {
        self.entries.get(name)
    }

    /// Records `identity` for `name`, persisting the record through
    /// `capability` when it changed. A name past [`MAX_ENTRIES`] replays
    /// without MCP identity rather than growing the record, which is not an
    /// error. The caller's in-memory copy is unchanged when persistence
    /// would outgrow [`MAX_BYTES`], matching the stored record exactly.
    ///
    /// # Errors
    ///
    /// Returns [`RememberError::RecordFull`] when storing `identity` beside
    /// this record's other names would outgrow [`MAX_BYTES`].
    pub async fn remember(
        &mut self,
        capability: Option<&mut SessionChildCapability>,
        name: &str,
        identity: ToolIdentity,
    ) -> Result<(), RememberError> {
        self.note(name, identity)?;
        if let (Some(capability), Some(unsaved)) = (capability, self.take_unsaved()) {
            unsaved.persist(capability).await;
        }
        Ok(())
    }

    /// Records `identity` for `name` in memory only, for a caller that must
    /// stay synchronous; [`Self::take_unsaved`] hands the change to whoever
    /// next holds the session's store.
    ///
    /// # Errors
    ///
    /// Returns [`RememberError::RecordFull`] under the same bound as
    /// [`Self::remember`].
    pub fn note(&mut self, name: &str, identity: ToolIdentity) -> Result<(), RememberError> {
        if let Some(current) = self.entries.get(name) {
            if *current == identity {
                return Ok(());
            }
        } else if self.entries.len() >= MAX_ENTRIES {
            return Ok(());
        }

        let mut staged = self.entries.clone();
        staged.insert(name.to_owned(), identity.clone());
        if serialize(&staged).len() > MAX_BYTES {
            return Err(RememberError::RecordFull);
        }

        self.entries.insert(name.to_owned(), identity);
        self.unsaved = true;
        Ok(())
    }

    /// The record as it now stands, when it changed since it was last
    /// handed out.
    pub fn take_unsaved(&mut self) -> Option<UnsavedRecord> {
        if !std::mem::take(&mut self.unsaved) {
            return None;
        }
        Some(UnsavedRecord(serialize(&self.entries)))
    }

    /// Loads the session's record; a session without one gets an empty
    /// record.
    ///
    /// # Errors
    ///
    /// Returns [`RecordLoadError`] when the session's managed children cannot
    /// be reached, or what was stored is not a valid record.
    pub async fn load(capability: &mut SessionChildCapability) -> Result<Self, RecordLoadError> {
        let file_name = ManagedName::new(FILE_NAME).expect("a valid managed name");
        let file = match capability
            .open_file_read_only(ManagedChildKind::ClientContext, &file_name)
            .await
        {
            Ok(file) => file,
            Err(ChildStoreError::NotFound) => return Ok(Self::new()),
            Err(error) => return Err(error.into()),
        };
        // The reader rejects a file that reaches its limit, so allow one byte
        // more to accept a record of exactly `MAX_BYTES`.
        let bytes = file.read_to_end(MAX_BYTES + 1).await?;
        parse(&bytes).ok_or(RecordLoadError::Invalid)
    }
}

fn serialize(entries: &BTreeMap<String, ToolIdentity>) -> String {
    let mut object = serde_json::Map::new();
    for (name, identity) in entries {
        object.insert(name.clone(), identity.to_json());
    }
    serde_json::Value::Object(object).to_string()
}

fn parse(bytes: &[u8]) -> Option<Record> {
    let raw: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(bytes).ok()?;
    let mut entries = BTreeMap::new();
    for (name, value) in raw {
        if entries.len() >= MAX_ENTRIES {
            break;
        }
        let object = value.as_object()?;
        let server = string_field(object, "server")?;
        let tool = string_field(object, "tool")?;
        let title = match object.get("title") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(text)) => usable_display_title(text),
            Some(_) => return None,
        };
        entries.insert(name, ToolIdentity { server, tool, title });
    }
    Some(Record {
        entries,
        unsaved: false,
    })
}

fn string_field(object: &serde_json::Map<String, serde_json::Value>, key: &str) -> Option<String> {
    match object.get(key)? {
        serde_json::Value::String(text) if !text.is_empty() => Some(text.clone()),
        _ => None,
    }
}

fn annotations_title(annotations_json: &str) -> Option<String> {
    let annotations: serde_json::Value = serde_json::from_str(annotations_json).ok()?;
    usable_display_title(annotations.get("title")?.as_str()?)
}

#[must_use]
fn usable_display_title(title: &str) -> Option<String> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().any(|ch| ch.is_control()) {
        return None;
    }
    Some(prefix_by_bytes(trimmed, MAX_TITLE_BYTES).to_owned())
}

#[cfg(test)]
mod tests;
