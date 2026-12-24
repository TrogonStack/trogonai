//! Recording the entry mutations a session can take back.

use std::time::SystemTime;

use trogonai_harness_contracts::ToolContext;
use trogonai_harness_host::FileSystem;
use trogonai_harness_types::{ToolCall, ToolName};
use trogonai_harness_workspace::{
    ChangeTracker, FileChange, MovedEntry, PathResolver, Preimage, ResolveMode, ResolvedPath, WorkspaceRoot,
};

use crate::dispatch::{DispatchOutcome, Dispatcher};
use crate::tool_args::ToolArguments;

mod constants;
use constants::MUTATION_SCOPE;

/// A tool whose effect on an entry the tracker can take back.
///
/// One value answers all three, and the caller matches on it rather than on a tool name it
/// would have to spell again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackedTool {
    /// `delete_file`, taken back by putting the file it removed back.
    Delete,
    /// `rename_file`, taken back by moving the entry to the name it had.
    Rename,
    /// `copy_file`, taken back at the destination it wrote over.
    Copy,
}

impl TrackedTool {
    /// Every tool a change tracker follows.
    pub const ALL: [Self; 3] = [Self::Delete, Self::Rename, Self::Copy];

    /// The name a model calls this tool by.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Delete => "delete_file",
            Self::Rename => "rename_file",
            Self::Copy => "copy_file",
        }
    }

    /// The tracked tool this name belongs to, when it is one of the three.
    #[must_use]
    pub fn of(name: &ToolName) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.name() == name.as_str())
    }

    /// Reads what the call is about to change, before it changes it.
    ///
    /// Answers `None` for a call whose arguments do not parse, whose paths do
    /// not resolve, or that was made with no workspace to resolve against. All
    /// three are calls the tool is going to refuse, and a refused call leaves
    /// nothing on the tracker's stack either way.
    pub async fn capture(self, call: &ToolCall, context: &ToolContext) -> Option<FileChange> {
        let root = WorkspaceRoot::new(context.primary_root()?).ok()?;
        let arguments = ToolArguments::parse(&call.arguments_json).ok()?;
        let files = context.host.files();
        match self {
            Self::Delete => {
                let path = self
                    .locate(&arguments, "path", ResolveMode::Existing, &root, context)
                    .await?;
                let previous = Preimage::capture(files, path.as_path()).await;
                Some(FileChange::Deleted {
                    path: path.into_path(),
                    previous,
                })
            }
            Self::Rename => {
                let from = self
                    .locate(&arguments, "old_path", ResolveMode::Existing, &root, context)
                    .await?;
                let to = self
                    .locate(&arguments, "new_path", ResolveMode::Create, &root, context)
                    .await?;
                let moved = MovedEntry::capture(files, from.as_path()).await;
                let overwritten = Preimage::capture(files, to.as_path()).await;
                Some(FileChange::Renamed {
                    from: from.into_path(),
                    to: to.into_path(),
                    moved,
                    overwritten,
                })
            }
            Self::Copy => {
                let destination = self
                    .locate(&arguments, "destination", ResolveMode::Create, &root, context)
                    .await?;
                let previous = Preimage::capture(files, destination.as_path()).await;
                Some(FileChange::Written {
                    path: destination.into_path(),
                    previous,
                })
            }
        }
    }

    /// Resolves one of this tool's path arguments the way the tool will.
    async fn locate(
        self,
        arguments: &ToolArguments,
        field: &str,
        mode: ResolveMode,
        root: &WorkspaceRoot,
        context: &ToolContext,
    ) -> Option<ResolvedPath> {
        let requested = arguments.required_string(field).ok()?;
        let mut resolver = PathResolver::new(context.host.file_system());
        if let Some(home) = context.home.as_ref() {
            resolver = resolver.with_home(home.clone());
        }
        resolver.resolve(root, requested, mode, MUTATION_SCOPE).await.ok()
    }
}

/// Captures what a tracked entry call is about to change, before it runs.
///
/// Returns `None` for any other tool, so a caller can call this for every
/// call it executes and only the three entry mutations leave a change.
pub async fn capture(call: &ToolCall, context: &ToolContext) -> Option<FileChange> {
    TrackedTool::of(&call.name)?.capture(call, context).await
}

/// Records a captured entry mutation and what it left behind.
pub async fn record(tracker: &mut ChangeTracker, at: SystemTime, change: FileChange, files: &dyn FileSystem) {
    tracker.record_observed(at, change, files).await;
}

/// Dispatch that writes down what the entry tools undid.
///
/// Here the tracker is borrowed for the call, so a session that has one records and a session
/// that does not never builds a [`TrackedMutations`] at all, and a capture that is not recorded
/// is simply dropped.
#[derive(Debug)]
pub struct TrackedMutations<'a> {
    dispatcher: &'a Dispatcher,
    tracker: &'a mut ChangeTracker,
}

impl<'a> TrackedMutations<'a> {
    /// Wraps a dispatcher so its entry mutations reach a tracker.
    #[must_use]
    pub fn new(dispatcher: &'a Dispatcher, tracker: &'a mut ChangeTracker) -> Self {
        Self { dispatcher, tracker }
    }

    /// Runs one call, recording it when it was one of the three and it worked.
    ///
    /// Every other call is dispatched exactly as it would have been. The
    /// preimage is read first and the record is written last, because between
    /// those two moments the file the record is about stops existing.
    pub async fn dispatch(&mut self, call: &ToolCall, context: &ToolContext) -> DispatchOutcome {
        let captured = match TrackedTool::of(&call.name) {
            Some(tool) => tool.capture(call, context).await,
            None => None,
        };
        let outcome = self.dispatcher.dispatch(call, context).await;
        if let Some(change) = captured
            && outcome.is_success()
        {
            record(self.tracker, context.host.clock().now(), change, context.host.files()).await;
        }
        outcome
    }
}

#[cfg(test)]
mod tests;
