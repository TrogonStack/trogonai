//! Reading one skill out of a catalog, from the name to the markup.
//!
//! The three steps this composes are separable on purpose. Deciding which skill
//! a name means is pure over a catalog, reading its resource is I/O, and
//! turning what was read into markup is pure again; keeping them apart is what
//! lets the first and last be tested without a disk. What this adds is the
//! order they go in, and the one thing that spans all three: a warning about an
//! incomplete catalog is decided before the read and attached after it, so a
//! skill that loaded and a catalog that did not both reach the model.

use std::path::Path;

use trogonai_harness_config::context_limits::{Limits, Name};
use trogonai_harness_host::{CancelToken, FileSystem, Tracer};
use trogonai_harness_tooling::limits::OutputLimit;

use crate::authority::SymlinkAuthorities;

use crate::content::{DEFAULT_SKILL_RESOURCE, skill_content, skill_whole_content};
use crate::contract::{SkillMetadataResult, parse_skill_file, resolve_metadata, resource_path_or_main};
use crate::diagnostic::resource_is_skill_file;
use crate::invocation::{
    Catalog, SkillExecution, SkillLoad, SkillLoadTarget, attach_discovery_notice, plan_skill_load,
};
use crate::invocation_error::exact_skill_not_found;
use crate::resource::{
    SkillResourceError, open_skill_resource, read_skill_resource, revalidate_primary_skill_identity,
};
use crate::skill_files::{list_skill_files, skill_files_trailer};

/// Which skill to read, and which part of it.
#[derive(Debug, Clone, Copy, Default)]
pub struct SkillRequest<'a> {
    /// The advertised name being asked for.
    pub name: &'a str,
    /// The advertised location, when the caller pinned one down.
    pub location: Option<&'a Path>,
    /// The file inside the skill, defaulting to the skill's own.
    pub resource: Option<&'a str>,
    /// Where in that file to continue from.
    pub offset: usize,
}

/// The catalog access and limits every read in this module needs, bundled
/// because they travel together on both public entry points below: a load
/// always needs somewhere to read from, something to read against, and the
/// budgets that shape what comes back.
#[derive(Clone, Copy)]
pub struct LoadEnv<'files, 'catalog> {
    /// Where resource bytes are actually read from.
    pub files: &'files dyn FileSystem,
    /// Where this load's spans are recorded.
    pub tracer: &'files Tracer,
    /// The skills this load may resolve `name`/`location` against.
    pub catalog: Catalog<'catalog>,
    /// Context-window budgets for chunking and truncation.
    pub limits: &'files Limits,
    /// The tool-result budget, when the caller has one.
    pub max_tool_result_bytes: Option<OutputLimit>,
    /// Where linked skills may resolve, as discovery of `catalog` allowed.
    pub authorities: &'files SymlinkAuthorities,
}

/// Whether a read returns one chunk or the whole resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LoadMode {
    /// A chunk bounded by context limits.
    #[default]
    Chunk,
    /// The entire resource in one piece.
    Whole,
}

/// Reads a skill from an already discovered catalog.
///
/// A name that reaches no skill, or a skill that has moved since discovery, is
/// answered rather than raised: the model asked for something reasonable and
/// gets told what to do instead. A resource that cannot be read is raised, not
/// answered, because at that point the skill exists and the failure belongs to
/// the machine rather than to the request.
pub async fn load_skill(env: LoadEnv<'_, '_>, request: SkillRequest<'_>) -> Result<SkillExecution, SkillResourceError> {
    load_by_identity(
        env,
        request.name,
        request.location,
        request.resource,
        request.offset,
        LoadMode::Chunk,
        None,
    )
    .await
}

/// Reads a whole skill resource from a catalog path that already advertised it.
pub async fn load_whole_by_location(
    env: LoadEnv<'_, '_>,
    location: &Path,
    resource: Option<&str>,
    cancel: &CancelToken,
) -> Result<SkillExecution, SkillResourceError> {
    let Some(skill) = env.catalog.skills.iter().find(|skill| skill.path() == location) else {
        let budget = env.max_tool_result_bytes.unwrap_or(OutputLimit { max_bytes: 4096 });
        return Ok(SkillExecution::Failure(crate::invocation::SkillOutput {
            model_output: exact_skill_not_found("", &location.to_string_lossy(), budget),
            ..Default::default()
        }));
    };
    load_by_identity(
        env,
        skill.name().as_str(),
        Some(location),
        resource,
        0,
        LoadMode::Whole,
        Some(cancel),
    )
    .await
}

async fn load_by_identity(
    env: LoadEnv<'_, '_>,
    name: &str,
    location: Option<&Path>,
    resource: Option<&str>,
    offset: usize,
    mode: LoadMode,
    cancel: Option<&CancelToken>,
) -> Result<SkillExecution, SkillResourceError> {
    let LoadEnv {
        files,
        tracer,
        catalog,
        limits,
        max_tool_result_bytes,
        authorities,
    } = env;
    // A cancelled request must not begin directory resolution or open a candidate.
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return Err(SkillResourceError::Cancelled);
    }

    let target = match plan_skill_load(
        files,
        tracer,
        catalog,
        authorities,
        name,
        location,
        max_tool_result_bytes,
    )
    .await
    {
        SkillLoad::Refused(execution) => return Ok(execution),
        SkillLoad::Read(target) => target,
    };

    let resource = resource_path_or_main(resource);
    let skill_file = open_skill_resource(files, &target.directory, DEFAULT_SKILL_RESOURCE).await?;
    let read = read_skill_resource(
        files,
        &target.directory,
        resource,
        limits.get(Name::SkillFileBytes),
        cancel,
    )
    .await?;
    let loaded_file = read
        .content_hash
        .map(|content_hash| crate::invocation::LoadedSkillFile {
            skill: target.skill.name().as_str().to_owned(),
            path: target.directory.join(resource),
            content_hash,
        });

    // Cancellation can land after the final chunk; do not revalidate or format
    // a completed read for a caller that has already stopped.
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return Err(SkillResourceError::Cancelled);
    }

    if !resource_is_skill_file(resource) {
        revalidate_primary_skill_identity(files, &skill_file, target.skill.name().as_str()).await?;
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(SkillResourceError::Cancelled);
        }
    }

    if mode == LoadMode::Whole {
        if resource_is_skill_file(resource) {
            let file_name = skill_file
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or(DEFAULT_SKILL_RESOURCE);
            let SkillMetadataResult::Valid(metadata) =
                resolve_metadata(parse_skill_file(read.text.as_bytes()), file_name)
            else {
                return Err(SkillResourceError::ResourceChanged);
            };
            if metadata.name() != target.skill.name().as_str() {
                return Err(SkillResourceError::ResourceChanged);
            }
        }
        let budget = max_tool_result_bytes.unwrap_or(OutputLimit { max_bytes: usize::MAX });
        let primary = crate::invocation::primary_budget(budget, target.discovery_notice.is_some());
        let trailer = skill_files_note(files, &target, resource, offset, cancel).await?;
        let whole = |trailer: &str| {
            skill_whole_content(
                target.skill.name().as_str(),
                target.skill.path(),
                resource,
                &read,
                limits,
                primary,
                trailer,
            )
        };
        // The note is advice: it is added only where it fits beside the whole
        // skill, so it can never push the skill's own text into truncation.
        let bare = whole("");
        let content = match bare {
            SkillExecution::Loaded(ref output)
                if !trailer.is_empty() && output.model_output.len() + trailer.len() <= primary.max_bytes =>
            {
                whole(&trailer)
            }
            bare => bare,
        };
        return Ok(
            attach_discovery_notice(content, target.discovery_notice, max_tool_result_bytes)
                .with_loaded_file(loaded_file),
        );
    }

    let trailer = skill_files_note(files, &target, resource, offset, cancel).await?;
    let content = skill_content(target.skill.name().as_str(), resource, &read, offset, limits, &trailer);
    Ok(attach_discovery_notice(content, target.discovery_notice, max_tool_result_bytes).with_loaded_file(loaded_file))
}

/// Where the skill's other files are, for the start of its own file only: a
/// resource read already knows, and a later chunk already said it.
///
/// A load cancelled while the files are listed is cancelled, not answered
/// with the skill and a listing cut short by the cancellation.
async fn skill_files_note(
    files: &dyn FileSystem,
    target: &SkillLoadTarget<'_>,
    resource: &str,
    offset: usize,
    cancel: Option<&CancelToken>,
) -> Result<String, SkillResourceError> {
    if !resource_is_skill_file(resource) || offset != 0 {
        return Ok(String::new());
    }
    let listing = list_skill_files(files, &target.directory, cancel).await?;
    Ok(skill_files_trailer(
        target.skill.name().as_str(),
        &target.directory,
        &listing,
    ))
}

#[cfg(test)]
mod tests;
