use trogon_sandbox_contract::FileWatchEventKind;

use crate::api::ApiError;

/// One change envd reported, already in the platform's event vocabulary.
///
/// Mapping from `filesystem.EventType`: CREATE is created; WRITE and CHMOD are modified;
/// REMOVE and RENAME are deleted (a rename reports the old name as gone and the new one as
/// a CREATE). `EVENT_TYPE_UNSPECIFIED` carries no change and is skipped. A missing type or a value this
/// worker does not know is an error, because dropping it would hide a change from the watcher.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct WatcherEvent {
    /// `FilesystemEvent.name`: the changed path relative to the watched directory.
    pub name: String,
    pub kind: FileWatchEventKind,
    /// From the event's entry, which envd omits for a removed path (then false).
    pub is_dir: bool,
}

impl WatcherEvent {
    /// Reads one envd event; `Ok(None)` for `EVENT_TYPE_UNSPECIFIED`, and an error for any other type this
    /// worker does not report.
    pub(super) fn from_value(event: &serde_json::Value) -> Result<Option<Self>, ApiError> {
        let unknown = || ApiError::Transport(format!("unexpected envd watcher event type in {event}"));
        let kind = match event.get("type").ok_or_else(unknown)? {
            serde_json::Value::String(name) => match name.as_str() {
                "EVENT_TYPE_CREATE" => FileWatchEventKind::Created,
                "EVENT_TYPE_WRITE" | "EVENT_TYPE_CHMOD" => FileWatchEventKind::Modified,
                "EVENT_TYPE_REMOVE" | "EVENT_TYPE_RENAME" => FileWatchEventKind::Deleted,
                "EVENT_TYPE_UNSPECIFIED" => return Ok(None),
                _ => return Err(unknown()),
            },
            serde_json::Value::Number(number) => match number.as_u64().ok_or_else(unknown)? {
                0 => return Ok(None),
                1 => FileWatchEventKind::Created,
                2 | 5 => FileWatchEventKind::Modified,
                3 | 4 => FileWatchEventKind::Deleted,
                _ => return Err(unknown()),
            },
            _ => return Err(unknown()),
        };
        let is_dir = event
            .get("entry")
            .and_then(|entry| entry.get("type"))
            .is_some_and(|kind| kind == "FILE_TYPE_DIRECTORY" || kind == 2);
        let name = event
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        Ok(Some(Self { name, kind, is_dir }))
    }
}
