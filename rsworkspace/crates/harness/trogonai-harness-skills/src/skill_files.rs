//! Where a loaded skill's own files are, said where the model reads the skill.
//!
//! A skill names its references, scripts and assets by paths relative to its
//! own directory. A model that is only handed the text of `SKILL.md` resolves
//! those against the workspace, misses, and goes searching. So a load of
//! `SKILL.md` ends with the skill's directory, which way relative paths
//! resolve, and the files that are there, in the shape the Agent Skills client
//! guide gives: a `Skill directory:` line, then `<skill_resources>`.
//!
//! The listing is a hint, not an inventory. It names regular files only,
//! skips hidden entries, links and vendored trees such as `node_modules`, and
//! stops early on a skill that carries a large tree; a listing cut short says
//! so rather than looking complete. It walks shallowest first and takes
//! files from each top-level directory in turn, so one wide or deep
//! directory cannot crowd `references/` or `scripts/` out of the caps.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use trogonai_harness_host::{CancelToken, DirectoryCoverage, DirectoryEntryLimit, FileSystem, FsError};
use trogonai_harness_text::ModelScalar;

use crate::WRITE_CANNOT_FAIL;
use crate::content::DEFAULT_SKILL_RESOURCE;
use crate::resource::SkillResourceError;

mod constants;
use constants::{MAX_LISTED_SKILL_FILE_BYTES, MAX_LISTED_SKILL_FILES, MAX_VISITED_SKILL_ENTRIES, VENDORED_DIRECTORIES};

/// The files a skill holds besides `SKILL.md`, as paths relative to it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SkillFiles {
    /// Relative paths, `/`-separated and sorted, within the listing's caps.
    pub listed: Vec<String>,
    /// What the listing left out.
    pub rest: Unlisted,
}

/// What a listing left out, so a short one does not pass for complete.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Unlisted {
    /// Nothing: every file is named.
    #[default]
    Nothing,
    /// This many files were found and not named.
    Files(usize),
    /// The walk stopped before seeing the whole skill.
    Unwalked,
}

/// Lists the files under a skill's directory.
///
/// Errors reading any one directory leave that directory out rather than
/// failing the load: the listing is advice, and the skill itself already read.
/// The listing then reports itself unwalked, so the gap does not pass for a
/// skill with no more files. A listing cancelled part way is
/// [`SkillResourceError::Cancelled`], not a short listing.
pub(crate) async fn list_skill_files(
    files: &dyn FileSystem,
    directory: &Path,
    cancel: Option<&CancelToken>,
) -> Result<SkillFiles, SkillResourceError> {
    let mut found = Vec::new();
    let mut pending = VecDeque::from([directory.to_path_buf()]);
    let mut budget = MAX_VISITED_SKILL_ENTRIES;
    let mut walked = true;
    while let Some(dir) = pending.pop_front() {
        if cancel.is_some_and(CancelToken::is_cancelled) {
            break;
        }
        if budget == 0 {
            walked = false;
            break;
        }
        let Some((entries, whole)) = children(files, &dir, budget).await else {
            walked = false;
            continue;
        };
        walked &= whole;
        budget = budget.saturating_sub(entries.len());
        for entry in entries {
            let Some(relative) = entry.strip_prefix(directory).ok().and_then(relative_name) else {
                continue;
            };
            if matches!(files.read_link(&entry).await, Ok(Some(_))) {
                continue;
            }
            match files.metadata(&entry).await {
                Ok(metadata) if metadata.is_dir && !is_vendored(&relative) => pending.push_back(entry),
                Ok(metadata) if metadata.is_file && relative != DEFAULT_SKILL_RESOURCE => found.push(relative),
                _ => {}
            }
        }
    }
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return Err(SkillResourceError::Cancelled);
    }
    let total = found.len();
    let mut bytes = 0;
    let mut listed: Vec<String> = fair_order(found)
        .into_iter()
        .take(MAX_LISTED_SKILL_FILES)
        .take_while(|file| {
            bytes += file.len();
            bytes <= MAX_LISTED_SKILL_FILE_BYTES
        })
        .collect();
    listed.sort();
    let rest = if !walked {
        Unlisted::Unwalked
    } else if total > listed.len() {
        Unlisted::Files(total - listed.len())
    } else {
        Unlisted::Nothing
    };
    Ok(SkillFiles { listed, rest })
}

/// Whether a directory is a vendored tree, whose files are dependencies, not
/// the skill's own.
fn is_vendored(relative: &str) -> bool {
    let name = relative.rsplit_once('/').map_or(relative, |(_, name)| name);
    VENDORED_DIRECTORIES.contains(&name)
}

/// The order the caps take files in: one from each top-level directory in
/// turn, shallowest first within each, so a wide or deep directory cannot
/// crowd the others out of the listing.
fn fair_order(found: Vec<String>) -> Vec<String> {
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for file in found {
        groups.entry(top_level(&file).to_owned()).or_default().push(file);
    }
    let mut groups: Vec<_> = groups
        .into_values()
        .map(|mut group| {
            group.sort_by(|a, b| depth(a).cmp(&depth(b)).then_with(|| a.cmp(b)));
            group.into_iter()
        })
        .collect();
    let mut ordered = Vec::new();
    while !groups.is_empty() {
        groups.retain_mut(|group| group.next().map(|file| ordered.push(file)).is_some());
    }
    ordered
}

/// How many directories deep a relative path sits.
fn depth(relative: &str) -> usize {
    relative.matches('/').count()
}

/// The top-level directory a relative path sits in, or `""` for a file at
/// the skill's root.
fn top_level(relative: &str) -> &str {
    relative.split_once('/').map_or("", |(top, _)| top)
}

/// At most `budget` children of `dir`, and whether that was all of them.
///
/// Reads no more than it may keep where the host can stop early, and falls back
/// to a whole listing where it cannot.
async fn children(files: &dyn FileSystem, dir: &Path, budget: usize) -> Option<(Vec<PathBuf>, bool)> {
    let limit = DirectoryEntryLimit::new(NonZeroUsize::new(budget)?);
    match files.read_dir_bounded(dir, limit).await {
        Ok(batch) => {
            let whole = batch.coverage() == DirectoryCoverage::Complete;
            Some((batch.into_entries(), whole))
        }
        Err(FsError::Unsupported) => {
            let mut entries = files.read_dir(dir).await.ok()?;
            let whole = entries.len() <= budget;
            entries.truncate(budget);
            Some((entries, whole))
        }
        Err(_) => None,
    }
}

/// A path relative to the skill, spelled with `/`, unless some part of it is
/// hidden or not UTF-8.
fn relative_name(relative: &Path) -> Option<String> {
    let parts = relative
        .components()
        .map(|component| component.as_os_str().to_str().filter(|part| !part.starts_with('.')))
        .collect::<Option<Vec<_>>>()?;
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// The lines a load of `SKILL.md` ends with.
#[must_use]
pub(crate) fn skill_files_trailer(skill_name: &str, directory: &Path, skill_files: &SkillFiles) -> String {
    let mut out = String::new();
    write!(
        out,
        "\nSkill directory: {}\nRelative paths in this skill are relative to the skill directory, not the workspace. Read them with skill(name=\"{}\", resource=\"<path>\"), or join them to the skill directory for other tools.",
        ModelScalar::encode(&directory.to_string_lossy()),
        ModelScalar::encode(skill_name),
    )
    .expect(WRITE_CANNOT_FAIL);
    let truncated = match skill_files.rest {
        Unlisted::Nothing if skill_files.listed.is_empty() => return out,
        Unlisted::Nothing => None,
        Unlisted::Files(more) => Some(format!(
            "{} of {} files",
            skill_files.listed.len(),
            skill_files.listed.len() + more
        )),
        Unlisted::Unwalked => Some(format!("{} files shown", skill_files.listed.len())),
    };
    out.push_str("\n<skill_resources>");
    for file in &skill_files.listed {
        write!(out, "\n  <file>{}</file>", ModelScalar::encode(file)).expect(WRITE_CANNOT_FAIL);
    }
    if let Some(truncated) = truncated {
        write!(out, "\n  <!-- list truncated: {truncated} -->").expect(WRITE_CANNOT_FAIL);
    }
    out.push_str("\n</skill_resources>");
    out
}

#[cfg(test)]
mod tests;
