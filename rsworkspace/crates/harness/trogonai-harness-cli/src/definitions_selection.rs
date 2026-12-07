//! `TROGONAI_AGENT_DEFINITIONS`: a directory whose Markdown files replace parts
//! of the agent definition the full agent runs under.
//!
//! Part `name` (`identity`, `safety`, `turn-guidance`, ...) is read from
//! `<directory>/<name>.md`, the same layout the WASM host's `--definitions`
//! serves. A part with no file keeps its shipped text, and an empty file drops
//! the part. The directory is read once, beside the entry's other selections,
//! so a missing directory or an unreadable part fails the launch with a
//! message instead of quietly running the shipped prompt.

mod constants;

use std::path::Path;

use constants::{SELECTED, VARIABLE};
use trogonai_harness_agent::builtin_prompt::{AgentDefinition, DefinitionPart};
use trogonai_harness_config::PromptPolicy;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host_native::definition_files::read_definition_part;

/// Reads the definition `environment` names, without installing it.
///
/// # Errors
///
/// Returns the message to print when the variable names a directory that is
/// missing or holds a part that cannot be read.
pub(crate) fn resolve(environment: &dyn Environment) -> Result<Option<AgentDefinition>, String> {
    let Some(value) = environment.var(VARIABLE).filter(|value| !value.trim().is_empty()) else {
        return Ok(None);
    };
    let directory = Path::new(value.trim());
    if !directory.is_dir() {
        return Err(format!("{VARIABLE}: {} is not a directory", directory.display()));
    }
    let mut definition = AgentDefinition::builtin();
    for part in DefinitionPart::ALL {
        if let Some(text) =
            read_definition_part(directory, part.name()).map_err(|error| format!("{VARIABLE}: {error}"))?
        {
            definition = definition.with_part(part, text);
        }
    }
    Ok(Some(definition))
}

/// Reads and installs the definition `environment` names, if it names one.
///
/// # Errors
///
/// See [`resolve`].
pub(crate) fn select(environment: &dyn Environment) -> Result<(), String> {
    let _ = SELECTED.set(resolve(environment)?.map(|definition| definition.policy()));
    Ok(())
}

/// The prompt policy the full agent runs under: the selected definition's, or
/// the shipped one when none was selected.
#[must_use]
pub fn policy() -> PromptPolicy {
    SELECTED
        .get()
        .cloned()
        .flatten()
        .unwrap_or_else(trogonai_harness_agent::builtin_prompt::policy)
}

#[cfg(test)]
mod tests;
