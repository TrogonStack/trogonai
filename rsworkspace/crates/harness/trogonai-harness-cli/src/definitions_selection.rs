//! `TROGONAI_AGENT_DEFINITIONS`: a directory whose Markdown files replace parts
//! of the agent definition the full agent runs under.
//!
//! Part `name` (`identity`, `safety`, `turn-guidance`, ...) is read from
//! `<directory>/<name>.md`, the same layout the WASM host's `--definitions`
//! serves. A part with no file keeps its shipped text, and an empty file drops
//! the part. The directory is read once, beside the entry's other selections,
//! so a missing directory or an unreadable part fails the launch with a
//! message instead of quietly running the shipped prompt.
//!
//! Two optional layers replace parts for some models only, as ADR#0103
//! decision 4 describes:
//!
//! - `families/<family>/<name>.md` for every model of one family
//!   (`anthropic`, `openai`, `gemini`, `grok`, `zai`, `unknown`), and
//! - `models/<model id>/<name>.md` for one model, where a model id with
//!   slashes (`vendor/model`) is a nested directory.
//!
//! A model's own parts win over its family's, which win over the directory's
//! own. Each turn runs under the layers for the model it is sent to.

mod constants;

use std::path::{Path, PathBuf};

use constants::{FAMILIES, MODELS, SELECTED, VARIABLE};
use trogonai_harness_agent::builtin_prompt::{AgentDefinition, DefinitionPart};
use trogonai_harness_config::{PromptPolicy, PromptScope};
use trogonai_harness_host::env::Environment;
use trogonai_harness_host_native::definition_files::read_definition_part;
use trogonai_harness_types::{ModelFamily, ModelId, ModelProfile};

/// Reads the definition `environment` names, without installing it.
///
/// # Errors
///
/// Returns the message to print when the variable names a directory that is
/// missing or holds a part that cannot be read.
pub(crate) fn resolve(environment: &dyn Environment) -> Result<Option<PromptPolicy>, String> {
    let Some(value) = environment.var(VARIABLE).filter(|value| !value.trim().is_empty()) else {
        return Ok(None);
    };
    let directory = Path::new(value.trim());
    if !directory.is_dir() {
        return Err(format!("{VARIABLE}: {} is not a directory", directory.display()));
    }
    let base = with_parts(AgentDefinition::builtin(), directory)?;
    let mut policy = base.policy();
    let mut families = Vec::new();
    for family in ModelFamily::ALL {
        let family_directory = directory.join(FAMILIES).join(family.name());
        if family_directory.is_dir() {
            let definition = with_parts(base.clone(), &family_directory)?;
            policy = policy.with_variant(PromptScope::Family(family), definition.policy());
            families.push((family, definition));
        }
    }
    for (model, model_directory) in model_directories(&directory.join(MODELS))? {
        // A model's parts layer over the family its id names. A turn routed
        // to a family its id does not name still finds this variant first,
        // with the directory's own parts under it.
        let family = ModelProfile::for_model(&model).family;
        let under = families
            .iter()
            .find(|(candidate, _)| *candidate == family)
            .map_or_else(|| base.clone(), |(_, definition)| definition.clone());
        let definition = with_parts(under, &model_directory)?;
        policy = policy.with_variant(PromptScope::Model(model), definition.policy());
    }
    Ok(Some(policy))
}

/// `definition` with each part `directory` has a file for replaced by it.
fn with_parts(mut definition: AgentDefinition, directory: &Path) -> Result<AgentDefinition, String> {
    for part in DefinitionPart::ALL {
        if let Some(text) =
            read_definition_part(directory, part.name()).map_err(|error| format!("{VARIABLE}: {error}"))?
        {
            definition = definition.with_part(part, text);
        }
    }
    Ok(definition)
}

/// Every directory under `models` that holds a part file, with the model id
/// its path below `models` spells.
fn model_directories(models: &Path) -> Result<Vec<(ModelId, PathBuf)>, String> {
    let mut found = Vec::new();
    if !models.is_dir() {
        return Ok(found);
    }
    let unreadable = |directory: &Path, error: std::io::Error| format!("{VARIABLE}: {}: {error}", directory.display());
    let mut pending = vec![(models.to_path_buf(), String::new())];
    while let Some((directory, slug)) = pending.pop() {
        let mut holds_part = false;
        for entry in std::fs::read_dir(&directory).map_err(|error| unreadable(&directory, error))? {
            let path = entry.map_err(|error| unreadable(&directory, error))?.path();
            if path.is_dir() {
                let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                    return Err(format!("{VARIABLE}: {} names no model", path.display()));
                };
                let child = if slug.is_empty() {
                    name.to_owned()
                } else {
                    format!("{slug}/{name}")
                };
                pending.push((path, child));
            } else if path.extension().is_some_and(|extension| extension == "md")
                && path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .and_then(DefinitionPart::from_name)
                    .is_some()
            {
                holds_part = true;
            }
        }
        if holds_part {
            let model = ModelId::new(slug.as_str())
                .map_err(|error| format!("{VARIABLE}: {} names no model: {error}", directory.display()))?;
            found.push((model, directory));
        }
    }
    found.sort_by(|left, right| left.0.as_str().cmp(right.0.as_str()));
    Ok(found)
}

/// Reads and installs the definition `environment` names, if it names one.
///
/// # Errors
///
/// See [`resolve`].
pub(crate) fn select(environment: &dyn Environment) -> Result<(), String> {
    let _ = SELECTED.set(resolve(environment)?);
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
