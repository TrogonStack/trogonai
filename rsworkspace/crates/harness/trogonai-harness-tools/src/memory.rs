//! The tool that remembers what a person asked the runtime to carry between sessions.

use crate::tool_schema::{ObjectSchema, Property, shipped_name};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use trogonai_harness_contracts::{
    CallPresentation, LabelArgKind, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::{FileSystem, FsError};
use trogonai_harness_types::{Profile, ToolActivityKind};

mod constants;
use constants::{CLEAR_FAILED, HOME_UNAVAILABLE, MAX_MEMORIES_BYTES, MEMORIES_FILE, MEMORY_DESCRIPTION};

/// What one `memory` call asks for.
///
/// Reading the name into a value here settles it in one place, and makes the fourth spelling
/// nobody handles unrepresentable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryAction {
    /// Adds a fact to the remembered set.
    Save,
    /// Reads the remembered set back.
    List,
    /// Throws the remembered set away.
    Clear,
}

impl MemoryAction {
    /// Reads an action name, or nothing when it names no action.
    #[must_use]
    pub fn parse(action: &str) -> Option<Self> {
        match action {
            "save" => Some(Self::Save),
            "list" => Some(Self::List),
            "clear" => Some(Self::Clear),
            _ => None,
        }
    }
}

/// The surface a `memory` call names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryRequest {
    /// What the call asks to be done.
    pub action: MemoryAction,
    /// The sentence a save is asking to keep.
    pub fact: Option<String>,
}

impl MemoryRequest {
    /// Reads the arguments of one call.
    ///
    /// # Errors
    ///
    /// Returns the sentence the model is shown, naming the field at fault.
    pub fn from_value(arguments: &serde_json::Value) -> Result<Self, String> {
        let object = arguments
            .as_object()
            .ok_or_else(|| String::from("memory arguments must be an object"))?;

        let action = object
            .get("action")
            .ok_or_else(|| String::from("memory field \"action\" is required"))?
            .as_str()
            .ok_or_else(|| String::from("memory field \"action\" must be a string"))?;
        let action = MemoryAction::parse(action)
            .ok_or_else(|| String::from("memory field \"action\" must be one of: save, list, clear"))?;

        // A save that named no fact is answered rather than refused, so there is nothing a
        // refusal here would add.
        let fact = object
            .get("fact")
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned);

        Ok(Self { action, fact })
    }
}

/// Saves, lists and clears the facts a person asked the runtime to remember.
#[derive(Debug)]
pub struct MemoryTool {
    spec: ToolSpec,
}

impl Default for MemoryTool {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryTool {
    /// Builds the tool.
    #[must_use]
    pub fn new() -> Self {
        Self {
            spec: ToolSpec {
                name: shipped_name("memory"),
                description: MEMORY_DESCRIPTION.into(),
                input_schema: ObjectSchema::open(
                    vec![
                        (
                            "action",
                            Property::string("Action to perform.").variants(&["save", "list", "clear"]),
                        ),
                        ("fact", Property::string("Fact to save (required for save action).")),
                    ],
                    vec!["action"],
                )
                .to_value(),
                // The spec carries one answer for every call, so it carries the strongest one,
                // and the per-call question is answered by `call_reads_only` where the
                // arguments are in hand.
                risk: ToolRisk::Irreversible,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
        }
    }

    /// Where this session's remembered facts are kept.
    fn memories_path(context: &ToolContext) -> Option<PathBuf> {
        context
            .host
            .profile()
            .cloned()
            .or_else(|| context.home.as_ref().map(Profile::in_home))
            .map(|profile| profile.root().join(MEMORIES_FILE))
    }
}

#[derive(Debug, thiserror::Error)]
enum MemoryStoreError {
    #[error("memory unavailable: {0}; saved memories were not changed")]
    Read(FsError),
    #[error(
        "memory size limit exceeded ({MAX_MEMORIES_BYTES} bytes); saved memories were not changed; reduce the saved facts before retrying"
    )]
    TooLarge,
    #[error(
        "memory unavailable: expected a valid JSON array of strings; saved memories were not changed; repair the file or explicitly clear memories before retrying"
    )]
    InvalidFormat,
    #[error("memory failed: {0}")]
    Write(#[from] FsError),
}

impl From<MemoryStoreError> for ToolError {
    fn from(error: MemoryStoreError) -> Self {
        Self::Failed(error.to_string())
    }
}

async fn load_memories(files: &dyn FileSystem, path: &Path) -> Result<Vec<String>, MemoryStoreError> {
    let bytes = match files.read_prefix(path, MAX_MEMORIES_BYTES + 1).await {
        Ok(bytes) => bytes,
        Err(FsError::NotFound(_)) => return Ok(Vec::new()),
        Err(error) => return Err(MemoryStoreError::Read(error)),
    };
    if bytes.len() > MAX_MEMORIES_BYTES {
        return Err(MemoryStoreError::TooLarge);
    }
    // Treating an unreadable store as empty would let the next save erase it.
    serde_json::from_slice(&bytes).map_err(|_| MemoryStoreError::InvalidFormat)
}

fn memories_json(memories: &[String]) -> String {
    let mut json = String::from("[");
    for (index, memory) in memories.iter().enumerate() {
        if index > 0 {
            json.push(',');
        }
        #[expect(clippy::expect_used, reason = "a string always serializes as JSON")]
        let encoded = serde_json::to_string(memory).expect("a string always serializes");
        let _ = write!(json, "\n  {encoded}");
    }
    if !memories.is_empty() {
        json.push('\n');
    }
    json.push_str("]\n");
    json
}

/// Writes the remembered facts back, making the profile directory if it is not
/// there yet.
///
/// Durability is the host's business here, so this asks the host to write and lets the host
/// decide how.
async fn save_memories(files: &dyn FileSystem, path: &Path, memories: &[String]) -> Result<(), MemoryStoreError> {
    let encoded = memories_json(memories);
    if encoded.len() > MAX_MEMORIES_BYTES {
        return Err(MemoryStoreError::TooLarge);
    }
    if let Some(parent) = path.parent() {
        files.create_dir_all(parent).await?;
    }
    files.write(path, encoded.as_bytes()).await?;
    Ok(())
}

#[async_trait(?Send)]
impl Tool for MemoryTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn requires_approval(&self) -> bool {
        true
    }

    fn validate(&self, arguments: &serde_json::Value) -> Result<(), String> {
        MemoryRequest::from_value(arguments).map(|_| ())
    }

    fn call_reads_only(&self, arguments: &serde_json::Value) -> bool {
        MemoryRequest::from_value(arguments).is_ok_and(|request| request.action == MemoryAction::List)
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Write)
            .labelled("Remembering", "Remembered")
            .naming(LabelArgKind::Action, "memory")
    }

    fn presentation_for(&self, arguments: &serde_json::Value) -> CallPresentation {
        // Read from the raw arguments rather than from a decoded call: a
        // surface describes what it was handed, including a call that will go
        // on to be refused.
        if arguments.get("action").and_then(serde_json::Value::as_str) != Some("list") {
            return self.presentation();
        }
        CallPresentation::new(ToolActivityKind::Read)
            .labelled("Listing", "Listed")
            .naming(LabelArgKind::None, "memories")
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let request = MemoryRequest::from_value(&arguments).map_err(ToolError::InvalidArguments)?;
        let Some(path) = Self::memories_path(context) else {
            return Ok(ToolOutcome::text(HOME_UNAVAILABLE));
        };
        let files = context.host.files();

        match request.action {
            MemoryAction::Save => {
                let Some(fact) = request.fact else {
                    return Ok(ToolOutcome::text("no fact provided"));
                };
                let mut memories = load_memories(files, &path).await?;
                if memories.contains(&fact) {
                    return Ok(ToolOutcome::text("remembered"));
                }
                memories.push(fact);
                save_memories(files, &path, &memories).await?;
                Ok(ToolOutcome::text("remembered"))
            }
            MemoryAction::List => {
                let memories = load_memories(files, &path).await?;
                if memories.is_empty() {
                    return Ok(ToolOutcome::text("No saved memories"));
                }
                let mut listing = String::new();
                for memory in &memories {
                    let _ = writeln!(listing, "- {memory}");
                }
                Ok(ToolOutcome::text(listing))
            }
            MemoryAction::Clear => {
                // Failing to remove the file is only a failure if the file is still there.
                if let Err(error) = files.remove(&path).await
                    && files.entry_exists(&path).await.unwrap_or(true)
                {
                    let _ = error;
                    return Err(ToolError::Failed(CLEAR_FAILED.to_owned()));
                }
                Ok(ToolOutcome::text("memories cleared"))
            }
        }
    }
}

#[cfg(test)]
mod tests;
