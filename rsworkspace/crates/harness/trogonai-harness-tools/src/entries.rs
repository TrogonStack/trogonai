//! The tools that act on filesystem entries rather than on their contents.
//!
//! What the model is told when something goes wrong is carried over sentence for
//! sentence. A failed mutation is not an error a model can retry blindly: the
//! answer to "target exists and is not a directory" is a different path, the
//! answer to "directory not empty" is to leave it alone, and a body that only
//! said "failed" would make both of those look the same.

use crate::tool_schema::{ObjectSchema, Property, shipped_name};
use std::fmt::Write as _;

use async_trait::async_trait;

use trogonai_harness_contracts::presentation::{CallPresentation, LabelArgKind};
use trogonai_harness_contracts::{
    ObservedEntry, PermissionTarget, TargetEntries, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::{FsError, Metadata};
use trogonai_harness_types::{CivilDateTime, ToolActivityKind, UnixMillis};
use trogonai_harness_workspace::{PathScope, ResolveError, ResolveMode};

use crate::fs::{Fields, describe, locate, resolve_error_name, shown, workspace};

mod constants;
use constants::{FILE_INFO_DESCRIPTION, FILE_PATH_DESCRIPTION};

/// The body a tool sends when a path argument named nowhere it could reach.
fn unresolved(what: &str, requested: &str, error: &ResolveError) -> ToolError {
    let name = resolve_error_name(error);
    ToolError::Failed(format!("Unable to resolve {what}: {requested} ({name})"))
}

/// The host answers with two independent flags rather than one kind, because a socket or a
/// device node is neither a directory nor a regular file and a tool that reads one because it
/// was not a directory blocks forever.
fn kind_label(metadata: &Metadata) -> &'static str {
    if metadata.is_dir {
        "directory"
    } else if metadata.is_file {
        "file"
    } else {
        "other"
    }
}

/// The extension of a path, when it has one and names a regular file.
///
/// Both are wrong in a way a model acts on: it asks what kind of file this is and is told a
/// directory name. The extension is taken from the last path component here, and a name that is
/// nothing but a leading dot has none.
fn extension_of(path: &str, metadata: &Metadata) -> Option<String> {
    if !metadata.is_file {
        return None;
    }
    std::path::Path::new(path)
        .extension()
        .map(|extension| extension.to_string_lossy().into_owned())
}

/// Reports what a path is, how big it is and when it last changed.
#[derive(Debug)]
pub struct FileInfoTool {
    spec: ToolSpec,
}

impl Default for FileInfoTool {
    fn default() -> Self {
        Self::new()
    }
}

impl FileInfoTool {
    /// Builds the tool.
    #[must_use]
    pub fn new() -> Self {
        Self {
            spec: ToolSpec {
                name: shipped_name("file_info"),
                description: FILE_INFO_DESCRIPTION.into(),
                input_schema: ObjectSchema::open(vec![("path", Property::string(FILE_PATH_DESCRIPTION))], vec!["path"])
                    .to_value(),
                risk: ToolRisk::ReadOnly,
                permission_target: PermissionTarget::PathExisting,
                permission_category: None,
            },
        }
    }
}

#[async_trait(?Send)]
impl Tool for FileInfoTool {
    fn runs_in_parallel(&self) -> bool {
        true
    }

    fn script_callable(&self) -> bool {
        true
    }

    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Read)
            .labelled("Checking", "Checked")
            .naming(LabelArgKind::Path, "a file")
    }

    fn target_entries(&self) -> TargetEntries {
        TargetEntries::Observed(ObservedEntry::Only)
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let decoded = Fields::of("file_info", &arguments)?.required_string("path")?;
        let requested = decoded.trim_matches([' ', '\t', '\r', '\n']).to_owned();
        if requested.is_empty() {
            return Err(ToolError::InvalidArguments(
                "file_info field \"path\" must not be empty".to_owned(),
            ));
        }

        let root = workspace(context)?;
        let target = locate(
            &requested,
            ResolveMode::Existing,
            PathScope::WorkspaceOrExternal,
            &root,
            context,
        )
        .await
        .map_err(|error| match error {
            // Asking about a path that is not there is the question this tool
            // exists to answer, so it is reported as a plain answer naming what
            // the model typed rather than as a resolution failure it would have
            // to read a resolver error name out of.
            ResolveError::Fs(FsError::NotFound(_)) => {
                ToolError::Failed(format!("file_info failed: not found: {requested}"))
            }
            other => unresolved("path", &requested, &other),
        })?;

        let relative = shown(&target, &root);
        let metadata = context
            .host
            .files()
            .metadata(target.as_path())
            .await
            .map_err(|error| match error {
                FsError::NotFound(_) => ToolError::Failed(format!("file_info failed: not found: {relative}")),
                other => describe(other),
            })?;

        let mut body = String::new();
        let _ = writeln!(body, "path: {relative}");
        let _ = writeln!(body, "type: {}", kind_label(&metadata));
        let _ = writeln!(body, "size: {} bytes", metadata.len);
        // A host that does not track modification times reports none, and the
        // line is left out rather than filled with an epoch nothing happened at.
        if let Some(modified) = metadata.modified.and_then(UnixMillis::from_system_time) {
            let _ = writeln!(body, "modified: {}", CivilDateTime::from_unix_millis(modified));
        }
        if let Some(extension) = extension_of(&relative, &metadata) {
            let _ = writeln!(body, "extension: {extension}");
        }

        Ok(ToolOutcome::text(body))
    }
}
