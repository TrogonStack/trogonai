//! The instruction and skill files a run read, for its provenance record.
//!
//! Two runs of the same build can differ only in what they were told. Naming
//! each file a run loaded, with a digest of what it held, lets a reader put two
//! result objects side by side and see which file changed between them.

use crate::json_object::{object, to_json};
use serde_json::Value;
use trogonai_harness_config::EMERGENCY_CEILING_BYTES;
use trogonai_harness_skills::LoadedSkillFile;
use trogonai_harness_types::context_note::{ContextNoteKind, ContextSourceStamp};
use trogonai_harness_types::{ContentHash, ContentHasher, HistoryTurn};

/// What a loaded file was to the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoadedFileKind {
    /// Project or global instructions delivered with the opening context.
    Instruction,
    /// A skill file or one of its resources.
    Skill,
}

impl LoadedFileKind {
    const fn name(self) -> &'static str {
        match self {
            Self::Instruction => "instruction",
            Self::Skill => "skill",
        }
    }
}

/// One file the run loaded, and the digest of what it held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoadedFile {
    pub(crate) kind: LoadedFileKind,
    /// The skill the file belongs to; `None` for instructions.
    pub(crate) skill: Option<String>,
    /// The instruction source as the context provider names it, or the path a
    /// skill file was read from.
    pub(crate) path: String,
    /// Lowercase hexadecimal SHA-256.
    ///
    /// For a skill file it covers every byte of the file, so it is what
    /// `sha256sum` prints for that file. For instructions it is the admitted
    /// revision the context provider stamped, which covers the section as the
    /// model was shown it, so it is written under a different key.
    pub(crate) sha256: String,
    /// For instructions, the SHA-256 of the whole file as it was when the run
    /// ended, so an outside tool can check it against the file with
    /// `sha256sum`. `None` for skills, whose `sha256` already covers the file,
    /// and for an instruction source that is not an absolute path or could not
    /// be read.
    ///
    /// It is read at the end rather than at load time because the loader's
    /// digest would have to cross the context service interface and the
    /// persisted note format. A run that edits its own instructions therefore
    /// reports the edited file here, while `delivered_sha256` still names what
    /// the model was shown.
    pub(crate) sha256_at_end: Option<String>,
}

/// The opening instructions, then each scoped section delivered in the turns
/// this run appended, each source revision once.
///
/// Only turns from `turns_before_run` on are read, so a resumed session does
/// not report what an earlier run was told. History that compaction shortened
/// below that point holds nothing from before this run, so all of it is read.
/// A reminder of rules already shown is not a new delivery and is skipped.
pub(crate) fn delivered_instructions(
    opening: &[ContextSourceStamp],
    history: &[HistoryTurn],
    turns_before_run: usize,
) -> Vec<ContextSourceStamp> {
    let this_run = history.get(turns_before_run..).unwrap_or(history);
    let scoped = this_run
        .iter()
        .filter_map(HistoryTurn::execution)
        .flat_map(|execution| &execution.context_notes)
        .filter(|persisted| matches!(persisted.note.kind, ContextNoteKind::ScopedRules))
        .flat_map(|persisted| &persisted.note.sources);
    let mut delivered: Vec<ContextSourceStamp> = Vec::new();
    for stamp in opening.iter().chain(scoped) {
        if !delivered.contains(stamp) {
            delivered.push(stamp.clone());
        }
    }
    delivered
}

/// The SHA-256 of the file an instruction source names, read now.
///
/// Only an absolute path is read: a source the context provider names some
/// other way is not a file this process can find on its own.
pub(crate) fn instruction_file_digest(source: &str) -> Option<ContentHash> {
    instruction_file_digest_within(source, EMERGENCY_CEILING_BYTES)
}

/// [`instruction_file_digest`] against a stated ceiling, so a test can reach
/// the oversized case without writing 64 MiB.
///
/// The run may have replaced the file since it was loaded, so the loader's
/// guards are repeated here: anything but a regular file is not read, and a
/// file over the ceiling is not hashed.
/// The file is streamed, and a file that grows past the ceiling while it is
/// read has no digest either.
fn instruction_file_digest_within(source: &str, ceiling: usize) -> Option<ContentHash> {
    use std::io::Read;

    let path = std::path::Path::new(source);
    if !path.is_absolute() {
        return None;
    }
    let ceiling = u64::try_from(ceiling).ok()?;
    // Opening a FIFO for reading blocks until a writer appears, so the type is
    // checked before the open, and again on the opened file in case the path
    // was swapped in between.
    let regular = |metadata: std::fs::Metadata| metadata.is_file() && metadata.len() <= ceiling;
    if !regular(std::fs::metadata(path).ok()?) {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    if !regular(file.metadata().ok()?) {
        return None;
    }
    let mut reader = file.take(ceiling.saturating_add(1));
    let mut hasher = ContentHasher::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut read: u64 = 0;
    loop {
        let count = reader.read(&mut buffer).ok()?;
        if count == 0 {
            break;
        }
        read = read.saturating_add(count as u64);
        if read > ceiling {
            return None;
        }
        hasher.update(&buffer[..count]);
    }
    Some(hasher.finish())
}

/// Instructions first, in delivery order, then skill files in the order first read.
///
/// `file_digest` hashes an instruction source's whole file now, or returns
/// `None` when it cannot.
pub(crate) fn loaded_files(
    instructions: &[ContextSourceStamp],
    skills: &[LoadedSkillFile],
    file_digest: impl Fn(&str) -> Option<ContentHash>,
) -> Vec<LoadedFile> {
    let instructions = instructions.iter().map(|stamp| LoadedFile {
        kind: LoadedFileKind::Instruction,
        skill: None,
        path: stamp.source.clone(),
        sha256: stamp.revision.to_string(),
        sha256_at_end: file_digest(&stamp.source).map(|digest| digest.to_string()),
    });
    let skills = skills.iter().map(|file| LoadedFile {
        kind: LoadedFileKind::Skill,
        skill: Some(file.skill.clone()),
        path: file.path.to_string_lossy().into_owned(),
        sha256: file.content_hash.to_string(),
        sha256_at_end: None,
    });
    instructions.chain(skills).collect()
}

/// The `loaded_files` array of the result object.
pub(crate) fn loaded_files_json(files: &[LoadedFile]) -> Value {
    Value::Array(
        files
            .iter()
            .map(|file| {
                let digest_key = match file.kind {
                    LoadedFileKind::Instruction => "delivered_sha256",
                    LoadedFileKind::Skill => "sha256",
                };
                let mut entry = object([("kind", to_json(&file.kind.name())), ("path", to_json(&file.path))]);
                entry[digest_key] = to_json(&file.sha256);
                if let Some(digest) = &file.sha256_at_end {
                    entry["sha256_at_end"] = to_json(digest);
                }
                if let Some(skill) = &file.skill {
                    entry["skill"] = to_json(&skill);
                }
                entry
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests;
