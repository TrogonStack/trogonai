//! What the tools that reach the filesystem share: resolving a path against the
//! workspace, and wording what went wrong the way the model is answered.

use std::path::Path;

use trogonai_harness_contracts::{ExecutionFailure, ToolContext, ToolError};
use trogonai_harness_host::FsError;
use trogonai_harness_types::ToolName;
use trogonai_harness_workspace::{PathResolver, PathScope, ResolveError, ResolveMode, ResolvedPath, WorkspaceRoot};

/// A schema written once in `trogonai_harness_tool_text`, as the value a spec holds.
#[expect(
    clippy::expect_used,
    reason = "every caller passes a schema constant that `every_shared_schema_is_a_json_object` parses"
)]
pub(crate) fn shared_schema(text: &str) -> serde_json::Value {
    serde_json::from_str(text).expect("a shared tool schema is JSON")
}

/// Turns a host filesystem error into something the model can act on.
pub(crate) fn describe(error: FsError) -> ToolError {
    match error {
        FsError::NotFound(path) => ToolError::Failed(format!("{} does not exist", path.display())),
        FsError::PermissionDenied(path) => ToolError::Denied(format!("permission denied reading {}", path.display())),
        FsError::WrongKind(path) => ToolError::InvalidArguments(format!("{} is not the expected kind", path.display())),
        FsError::NotUtf8(path) => ToolError::Failed(format!(
            "{} is not UTF-8 text and cannot be read as such",
            path.display()
        )),
        FsError::AlreadyExists(path) => ToolError::Failed(format!("{} already exists", path.display())),
        FsError::NotEmpty(path) => ToolError::Failed(format!("{} is not empty", path.display())),
        FsError::OutOfDescriptors(path) => ToolError::Failed(format!(
            "too many open files to open {}; retry with fewer calls at once",
            path.display()
        )),
        FsError::Other { path, message } => ToolError::Failed(format!("{}: {message}", path.display())),
        FsError::Unsupported => ToolError::Failed("this host has no filesystem".to_owned()),
    }
}

/// The workspace a call resolves against.
pub(crate) fn workspace(context: &ToolContext) -> Result<WorkspaceRoot, ToolError> {
    let root = context
        .primary_root()
        .ok_or_else(|| ToolError::Denied("no workspace root is configured".to_owned()))?;
    WorkspaceRoot::new(root).map_err(|error| ToolError::Denied(error.to_string()))
}

/// Where a path argument lands.
pub(crate) async fn locate(
    requested: &str,
    mode: ResolveMode,
    scope: PathScope,
    root: &WorkspaceRoot,
    context: &ToolContext,
) -> Result<ResolvedPath, ResolveError> {
    let mut resolver = PathResolver::new(context.host.file_system());
    if let Some(home) = context.home.as_ref() {
        resolver = resolver.with_home(home.clone());
    }
    resolver.resolve(root, requested, mode, scope).await
}

/// A resolved path in terms the model could send back.
pub(crate) fn shown(path: &ResolvedPath, root: &WorkspaceRoot) -> String {
    let relative = root.relativize(path.as_path()).display().to_string();
    if relative.is_empty() { ".".to_owned() } else { relative }
}

/// Turns a resolution failure into something the model can act on.
pub(crate) fn refuse(error: ResolveError) -> ToolError {
    match error {
        ResolveError::Fs(failure) => describe(failure),
        other => ToolError::Denied(other.to_string()),
    }
}

pub(crate) fn host_error_name(error: &FsError) -> &'static str {
    match error {
        FsError::NotFound(_) => "FileNotFound",
        FsError::PermissionDenied(_) => "AccessDenied",
        FsError::WrongKind(_) => "NotDir",
        FsError::AlreadyExists(_) => "PathAlreadyExists",
        FsError::NotEmpty(_) => "DirNotEmpty",
        FsError::NotUtf8(_) | FsError::OutOfDescriptors(_) | FsError::Other { .. } | FsError::Unsupported => {
            "Unexpected"
        }
    }
}

pub(crate) fn resolve_error_name(error: &ResolveError) -> &'static str {
    match error {
        ResolveError::Empty | ResolveError::InvalidPath { .. } => "InvalidPath",
        ResolveError::HomeNotSet => "HomeNotSet",
        ResolveError::PathOutsideWorkspace(_) => "PathOutsideWorkspace",
        ResolveError::Fs(failure) => host_error_name(failure),
    }
}

/// Why a path could not be reached, in the terms the model is answered in.
///
/// An operating system refusal gets its own body because the answer to it is not another path:
/// it is a permission the person running runtime has to grant, and the body says which one.
pub(crate) enum Refusal {
    /// The host refused access.
    AccessDenied(&'static str),
    /// Anything else, reported as the argument that was wrong.
    Failed(&'static str),
}

impl Refusal {
    pub(crate) fn of_host(error: &FsError) -> Self {
        let name = host_error_name(error);
        if matches!(error, FsError::PermissionDenied(_)) {
            Self::AccessDenied(name)
        } else {
            Self::Failed(name)
        }
    }

    pub(crate) fn of_resolution(error: &ResolveError) -> Self {
        match error {
            ResolveError::Fs(failure) => Self::of_host(failure),
            other => Self::Failed(resolve_error_name(other)),
        }
    }
}

/// The body a tool sends when the operating system refused it a path.
///
/// A sentence would tell the model to try another path, and there is no other path to try: what
/// is missing is a permission, and only the person running runtime can grant it.
pub(crate) fn access_denied_body(tool: ToolName, path: &str, error: &'static str) -> ToolError {
    ToolError::Failed(ExecutionFailure::access_denied(tool, Path::new(path), error).to_json())
}

/// The string fields a typed file mutation reads out of its arguments.
///
/// What the model is told is how it fixes the call, so the sentences are part of the tool.
///
/// Each reference decoder reports one further message, `<tool> arguments must be
/// valid JSON`. It has nowhere to come from here: arguments reach a tool already
/// parsed, so a call that is not JSON is refused before any tool sees it.
/// How a tool words a field it does not have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnknownField {
    /// `web_fetch`, which allows one field and says so.
    NotAllowed,
    /// `web_search`, which supports three.
    NotSupported,
}

impl UnknownField {
    const fn phrase(self) -> &'static str {
        match self {
            Self::NotAllowed => "is not allowed",
            Self::NotSupported => "is not supported",
        }
    }
}

pub(crate) struct Fields<'a> {
    tool: &'static str,
    object: &'a serde_json::Map<String, serde_json::Value>,
}

impl<'a> Fields<'a> {
    pub(crate) fn of(tool: &'static str, arguments: &'a serde_json::Value) -> Result<Self, ToolError> {
        let object = arguments
            .as_object()
            .ok_or_else(|| ToolError::InvalidArguments(format!("{tool} arguments must be an object")))?;
        Ok(Self { tool, object })
    }

    /// Refuses a call that carries a field the tool does not have.
    ///
    /// The two web tools word this differently, `is not allowed` against `is not supported`,
    /// and both wordings are carried over: the sentence is what a model corrects its next call
    /// from.
    pub(crate) fn only(&self, allowed: &[&str], wording: UnknownField) -> Result<(), ToolError> {
        let tool = self.tool;
        let phrase = wording.phrase();
        match self.object.keys().find(|key| !allowed.contains(&key.as_str())) {
            None => Ok(()),
            Some(unknown) => Err(ToolError::InvalidArguments(format!(
                "{tool} field \"{unknown}\" {phrase}"
            ))),
        }
    }

    pub(crate) fn string(&self, name: &str) -> Result<String, ToolError> {
        let tool = self.tool;
        match self.object.get(name) {
            None => Err(ToolError::InvalidArguments(format!(
                "{tool} requires string field \"{name}\""
            ))),
            Some(serde_json::Value::String(value)) => Ok(value.clone()),
            Some(_) => Err(ToolError::InvalidArguments(format!(
                "{tool} field \"{name}\" must be a string"
            ))),
        }
    }

    /// A required field, in the wording the four entry tools use for it.
    ///
    /// Both are carried over rather than unified, because the sentence is what a model corrects
    /// its next call from and nothing is gained by teaching it a wording no reference build
    /// ever sent.
    pub(crate) fn required_string(&self, name: &str) -> Result<String, ToolError> {
        let tool = self.tool;
        match self.object.get(name) {
            None => Err(ToolError::InvalidArguments(format!(
                "{tool} field \"{name}\" is required"
            ))),
            Some(serde_json::Value::String(value)) => Ok(value.clone()),
            Some(_) => Err(ToolError::InvalidArguments(format!(
                "{tool} field \"{name}\" must be a string"
            ))),
        }
    }

    /// An optional field that still has to be a string when it is there.
    ///
    /// A search root sent as a number is a call that meant to narrow the search,
    /// and answering it with a search of the whole workspace answers a question
    /// nobody asked.
    pub(crate) fn optional_typed_string(&self, name: &str) -> Result<Option<&str>, ToolError> {
        let tool = self.tool;
        match self.object.get(name) {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(serde_json::Value::String(value)) => Ok(Some(value.as_str())),
            Some(_) => Err(ToolError::InvalidArguments(format!(
                "{tool} field \"{name}\" must be a string"
            ))),
        }
    }

    /// A list of strings, where absent and empty are the same request.
    ///
    /// A wrongly typed item names its position, because a list a model built
    /// from several sources is one a model can fix only if it is told which
    /// entry went wrong.
    pub(crate) fn optional_string_list(&self, name: &str) -> Result<Vec<String>, ToolError> {
        let tool = self.tool;
        let Some(value) = self.object.get(name) else {
            return Ok(Vec::new());
        };
        let items = value.as_array().ok_or_else(|| {
            ToolError::InvalidArguments(format!("{tool} field \"{name}\" must be an array of strings"))
        })?;
        items
            .iter()
            .enumerate()
            .map(|(index, item)| match item {
                serde_json::Value::String(text) => Ok(text.clone()),
                _ => Err(ToolError::InvalidArguments(format!(
                    "{tool} field \"{name}\" item {index} must be a string"
                ))),
            })
            .collect()
    }

    /// A bounded whole number the tool has a default for.
    ///
    /// A wrong-typed value here is refused rather than
    /// ignored. A misspelled string is a field the caller did not mean to send;
    /// a `head_limit` of `-1` or `"5"` is one it did, and silently answering the
    /// unlimited default for it hands back a different result than was asked for.
    /// `description` names the bound in the refusal, so the caller is told which
    /// numbers are allowed rather than only that this one was not.
    pub(crate) fn optional_integer(
        &self,
        name: &str,
        minimum: i64,
        description: &str,
    ) -> Result<Option<usize>, ToolError> {
        let Some(value) = self.object.get(name) else {
            return Ok(None);
        };
        let tool = self.tool;
        let refuse = || ToolError::InvalidArguments(format!("{tool} field \"{name}\" must be a {description} integer"));
        let number = value.as_i64().ok_or_else(refuse)?;
        if number < minimum {
            return Err(refuse());
        }
        usize::try_from(number).map(Some).map_err(|_| refuse())
    }
}

pub(crate) use trogonai_harness_workspace::glob_output::CandidateNotes;
