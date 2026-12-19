//! The workspace guidance file a style hands its model, in front of a prompt
//! or at the end of the system prompt.

mod constants;
mod discovery;

use std::path::{Path, PathBuf};

use trogonai_harness_config::PromptPolicy;
use trogonai_harness_host::{FileSystem, FsError};

pub use constants::FREEHAND_INSTRUCTION_FILES;
use constants::{BLOCK_TAG, PROJECT_CONTEXT_HEADING};
pub use discovery::{
    DiscoveredInstruction, InstructionDiscovery, append_discovered_to_system_prompt, discover_instructions,
    prepend_discovered,
};
pub use discovery::{InstructionGrant, InstructionOrigin, InstructionTrust, InstructionWalk};

/// One guidance file, read whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instructions {
    file_name: String,
    content: String,
}

impl Instructions {
    /// Guidance read from `file_name`.
    #[must_use]
    pub fn new(file_name: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            file_name: file_name.into(),
            content: content.into(),
        }
    }

    /// The name the guidance was found under, as the caller listed it.
    #[must_use]
    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    /// What the file says.
    #[must_use]
    pub fn content(&self) -> &str {
        &self.content
    }

    /// `prompt` with this guidance in front of it, inside a block naming its file.
    ///
    /// The block opens with `<instructions source="NAME">` and closes with
    /// `</instructions>` on lines of their own, and a blank line separates it
    /// from the prompt.
    #[must_use]
    pub fn prepend_to(&self, prompt: &str) -> String {
        let line_end = if self.content.ends_with('\n') { "" } else { "\n" };
        format!(
            "<{BLOCK_TAG} source=\"{}\">\n{}{line_end}</{BLOCK_TAG}>\n\n{prompt}",
            self.file_name, self.content
        )
    }

    /// `system_prompt` with this guidance after it, under a heading of its own
    /// that names the file.
    ///
    /// A blank line separates the heading from the prompt before it; an empty
    /// prompt leaves the heading first.
    #[must_use]
    pub fn append_to_system_prompt(&self, system_prompt: &str) -> String {
        let prompt = system_prompt.trim_end();
        let separator = if prompt.is_empty() { "" } else { "\n\n" };
        format!(
            "{prompt}{separator}{PROJECT_CONTEXT_HEADING}\n\nFrom {}:\n\n{}",
            self.file_name,
            self.content.trim_end()
        )
    }

    /// `policy` with this guidance at the end of its system prompt.
    ///
    /// The guidance becomes part of the prompt the session's turns run under,
    /// so the digest each turn records names it too. Only the shared prompt is
    /// kept: a style's policy comes from one definition and has no per-model
    /// variants.
    #[must_use]
    pub fn join_system_prompt(&self, policy: &PromptPolicy) -> PromptPolicy {
        let shared = policy.shared();
        PromptPolicy::new(self.append_to_system_prompt(shared.system_prompt()))
            .with_turn_guidance(shared.turn_guidance().to_owned())
            .with_finish_review(shared.finish_review().unwrap_or_default().to_owned())
    }
}

/// A guidance file exists but could not be used.
#[derive(Debug, thiserror::Error)]
pub enum InstructionsError {
    /// The file is there and the host would not read it.
    #[error("could not read {path}: {source}")]
    Unreadable {
        /// Where the file was looked for.
        path: PathBuf,
        /// What the host reported.
        #[source]
        source: FsError,
    },
    /// The file is not UTF-8 text.
    #[error("{0} is not valid UTF-8")]
    NotUtf8(PathBuf),
}

/// The first of `names` that exists directly under `root`, with its content.
///
/// Names are tried in order and a missing file moves on to the next. `None`
/// means none of them exists.
///
/// # Errors
///
/// Returns [`InstructionsError`] when a listed file exists but cannot be read
/// or is not UTF-8. Later names are not tried, so a broken first choice is
/// never silently replaced by a second one.
pub async fn load_instructions(
    files: &dyn FileSystem,
    root: &Path,
    names: &[&str],
) -> Result<Option<Instructions>, InstructionsError> {
    for name in names {
        let path = root.join(name);
        let bytes = match files.read(&path).await {
            Ok(bytes) => bytes,
            Err(FsError::NotFound(_)) => continue,
            Err(source) => return Err(InstructionsError::Unreadable { path, source }),
        };
        let content = String::from_utf8(bytes).map_err(|_| InstructionsError::NotUtf8(path))?;
        return Ok(Some(Instructions::new(*name, content)));
    }
    Ok(None)
}

#[cfg(test)]
mod tests;
