//! Installing durable prompt history into the active input runtime.

use trogonai_harness_input::PromptHistory;
use trogonai_harness_session::durable::DurableBytes;
use trogonai_harness_session::prompt_history::PromptHistoryError;
use trogonai_harness_session::prompt_history_runtime::PromptHistoryRuntime;

pub use crate::constants::STARTUP_HISTORY_LIMIT;

/// Why durable entries could not be installed into the text composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InstallPromptHistoryError {
    /// A durable prompt contains bytes that are not UTF-8 text.
    #[error("a durable prompt history entry is not text")]
    EntryIsNotText,
}

/// Why startup prompt history could not be loaded and installed.
#[derive(Debug, thiserror::Error)]
pub enum LoadPromptHistoryError {
    /// The durable history could not be read.
    #[error(transparent)]
    History(#[from] PromptHistoryError),
    /// A durable entry could not be represented by the text composer.
    #[error(transparent)]
    Install(#[from] InstallPromptHistoryError),
}

/// Replaces the composer's prompt history with `entries`, oldest first.
///
/// The composer is left unchanged when any durable entry is not text.
///
/// # Errors
///
/// Returns [`InstallPromptHistoryError::EntryIsNotText`] when an entry cannot
/// be represented by the UTF-8 composer.
pub fn install_prompt_history(
    prompts: &mut PromptHistory,
    entries: &[DurableBytes],
) -> Result<(), InstallPromptHistoryError> {
    let texts = entries
        .iter()
        .map(|entry| entry.as_str().ok_or(InstallPromptHistoryError::EntryIsNotText))
        .collect::<Result<Vec<_>, _>>()?;
    prompts.install_text_entries(&texts);
    Ok(())
}

/// Loads the newest startup-sized window and installs it oldest first.
///
/// # Errors
///
/// Returns [`LoadPromptHistoryError`] when storage cannot be read or an entry
/// cannot be represented by the text composer.
pub async fn load_and_install_prompt_history(
    runtime: &mut PromptHistoryRuntime,
    workspace_root: &str,
    prompts: &mut PromptHistory,
) -> Result<(), LoadPromptHistoryError> {
    let entries = runtime.load_recent(workspace_root, STARTUP_HISTORY_LIMIT).await?;
    install_prompt_history(prompts, &entries)?;
    Ok(())
}

#[cfg(test)]
mod tests;
