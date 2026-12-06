//! Where the `definitions` import gets the parts of the guest's agent definition.

use std::path::PathBuf;

use trogonai_harness_agent::builtin_prompt::DefinitionPart;
use trogonai_harness_host_native::definition_files::{
    DefinitionReadError, MAX_DEFINITION_BYTES, is_definition_name, read_definition_part,
};

use crate::StorageFuture;
use crate::core::trogonstack::trogonai::definitions::DefinitionError;

/// A source of named agent definition parts.
///
/// An absent part is left out of the guest's definition.
pub trait DefinitionSource: Send + Sync + 'static {
    /// The text of the part called `name`, whose shape the host has already
    /// checked.
    fn definition(&self, name: String) -> StorageFuture<'_, Result<Option<String>, DefinitionError>>;
}

/// What the guest gets when it asks `source` for part `name`.
///
/// The name's shape and the size limit are checked here rather than in each
/// source, so they hold for every source an embedder installs.
pub(crate) async fn serve(source: &dyn DefinitionSource, name: String) -> Result<Option<String>, DefinitionError> {
    if !is_definition_name(&name) {
        return Err(DefinitionError::InvalidName);
    }
    match source.definition(name).await? {
        Some(text) if text.len() > MAX_DEFINITION_BYTES => Err(DefinitionError::TooLarge),
        served => Ok(served),
    }
}

/// A source with no parts, so the guest runs with no system prompt.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoDefinitions;

impl DefinitionSource for NoDefinitions {
    fn definition(&self, _name: String) -> StorageFuture<'_, Result<Option<String>, DefinitionError>> {
        Box::pin(async { Ok(None) })
    }
}

/// The definition the agent ships with: its system prompt sections and turn
/// guidance, under their part names.
#[derive(Debug, Default, Clone, Copy)]
pub struct BuiltinDefinitions;

impl DefinitionSource for BuiltinDefinitions {
    fn definition(&self, name: String) -> StorageFuture<'_, Result<Option<String>, DefinitionError>> {
        let text = builtin_part(&name);
        Box::pin(async move { Ok(text) })
    }
}

fn builtin_part(name: &str) -> Option<String> {
    DefinitionPart::from_name(name).map(|part| part.builtin().to_owned())
}

/// Parts read from `<directory>/<name>.md`, over the built-in definition: a
/// part with no file keeps its built-in text, and an empty file drops it.
#[derive(Debug, Clone)]
pub struct DirectoryDefinitions {
    directory: PathBuf,
}

impl DirectoryDefinitions {
    /// Serves the Markdown files in `directory`.
    #[must_use]
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }
}

impl DefinitionSource for DirectoryDefinitions {
    fn definition(&self, name: String) -> StorageFuture<'_, Result<Option<String>, DefinitionError>> {
        let directory = self.directory.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                read_definition_part(&directory, &name).map(|text| text.or_else(|| builtin_part(&name)))
            })
            .await
            .map_err(|_| DefinitionError::Failed)?
            .map_err(|error| match error {
                DefinitionReadError::InvalidName(_) => DefinitionError::InvalidName,
                DefinitionReadError::TooLarge(_) => DefinitionError::TooLarge,
                DefinitionReadError::NotText(_) | DefinitionReadError::Io { .. } => DefinitionError::Failed,
            })
        })
    }
}

#[cfg(test)]
mod tests;
