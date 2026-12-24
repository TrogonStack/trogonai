//! What the browser build advertises, and the one tool it advertises.
//!
//! A browser workspace has no operating system behind it: no native paths, no
//! git, no processes that outlive a call. So the build projects the whole tool
//! list down to one tool, and that tool down to one action. It is still called
//! `shell`, because the model has been trained on the name and the argument
//! it must send is the same argument, but everything the projection cannot
//! honour is refused before it is decoded rather than attempted and failed.

use std::path::PathBuf;
use std::sync::Arc;

use trogonai_harness_tooling::{ReadOnlyTools, Registry};

use crate::browser_shell::BrowserWorkspaceShell;
use crate::builtin_tools::{builtin_registry, read_only_tools};
use crate::terminal::CapturedCommands;

pub use crate::browser_shell::DESCRIPTION as SHELL_DESCRIPTION;

mod constants;
pub use constants::MODEL_CONTEXT;

/// Which build's tools are being advertised.
pub enum ToolBuild {
    /// The build that runs on a machine.
    Native {
        /// Where a skill this build installs is read back from.
        managed_skills_dir: PathBuf,
    },
    /// The browser build, over whatever runs commands in its workspace.
    BrowserWorkspace(Option<Arc<dyn CapturedCommands>>),
}

impl std::fmt::Debug for ToolBuild {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Native { managed_skills_dir } => formatter
                .debug_struct("Native")
                .field("managed_skills_dir", managed_skills_dir)
                .finish(),
            Self::BrowserWorkspace(commands) => formatter
                .debug_tuple("BrowserWorkspace")
                .field(&commands.is_some())
                .finish(),
        }
    }
}

impl ToolBuild {
    /// The tools this build advertises.
    #[must_use]
    #[expect(
        clippy::expect_used,
        reason = "a registry holding one tool has no name for it to collide with"
    )]
    pub fn registry(&self) -> Registry {
        match self {
            Self::Native { managed_skills_dir } => builtin_registry(managed_skills_dir.clone()),
            Self::BrowserWorkspace(None) => Registry::new(),
            Self::BrowserWorkspace(Some(commands)) => Registry::new()
                .with(Arc::new(BrowserWorkspaceShell::new(commands.clone())))
                .expect("one tool cannot collide with itself"),
        }
    }

    /// Which of them a read-only role is still allowed to call.
    #[must_use]
    pub fn read_only_tools(&self) -> ReadOnlyTools {
        match self {
            Self::Native { .. } => read_only_tools(),
            Self::BrowserWorkspace(_) => ReadOnlyTools::none(),
        }
    }
}

#[cfg(test)]
mod tests;
