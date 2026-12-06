//! The markup one read of a skill resource turns into.
//!
//! A skill is read a chunk at a time, because a skill long enough to matter is
//! long enough to crowd out the conversation it was loaded into. Every chunk
//! carries where it started and where the next one starts, so the model can
//! ask for the rest without counting bytes itself, and a chunk that ends early
//! says which ceiling ended it and which flag would raise it.
//!
//! Two different ceilings can end a read, and they are not the same fact. A
//! chunk ceiling means there is more text and it is still reachable; a file
//! ceiling means the rest of the file was never read at all and asking for a
//! further offset will not produce it. The markup distinguishes them because
//! the useful next move differs.

use std::fmt::Write as _;
use std::path::Path;

use trogonai_harness_config::context_limits::{LimitSource, Limits, Name, Resolved};
use trogonai_harness_text::ModelScalar;
use trogonai_harness_text::boundary::line_safe_prefix;
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tooling::model_output::ModelOutput;
use trogonai_harness_types::ToolName;

use crate::WRITE_CANNOT_FAIL;
use crate::display::CONTENT_NAME_PREFIX;
use crate::invocation::{SkillExecution, SkillOutput, context_limit_failure};
use crate::invocation_error::bounded_skill_error;
use crate::resource_limit::{
    skill_chunk_blocked_marker, skill_chunk_notice, skill_file_blocked_marker, skill_file_blocked_notice,
    write_skill_file_blocked_marker,
};

mod constants;
pub use constants::DEFAULT_SKILL_RESOURCE;

/// What came back from reading a skill's resource, and how much was there.
///
/// The text is what the file-byte ceiling allowed to be read; `observed_bytes`
/// is what the file actually holds. They differ exactly when the ceiling cut
/// the read short, which is the one case where a further offset would find
/// nothing and the reader has to be told so.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillResourceRead {
    /// The text that was read, already cut to the file-byte ceiling.
    pub text: String,
    /// How many bytes the resource holds, whether or not they were read.
    pub observed_bytes: usize,
    /// SHA-256 of every byte of the resource, when every byte was read.
    ///
    /// It covers the file rather than `text`, so an edit past the size limit
    /// still changes it. `None` when the file is past the emergency ceiling.
    pub content_hash: Option<trogonai_harness_types::ContentHash>,
}

impl SkillResourceRead {
    /// A read that got the whole resource.
    #[must_use]
    pub fn whole(text: impl Into<String>) -> Self {
        let text = text.into();
        let observed_bytes = text.len();
        let content_hash = Some(trogonai_harness_types::ContentHash::of(text.as_bytes()));
        Self {
            text,
            observed_bytes,
            content_hash,
        }
    }

    /// Whether the file-byte ceiling stopped this read short of the resource.
    #[must_use]
    pub fn is_partial(&self) -> bool {
        self.observed_bytes > self.text.len()
    }
}

/// One chunk of a skill resource, as the model receives it.
///
/// `trailer` follows the chunk's text inside the markup; a load of `SKILL.md`
/// uses it to say where the skill's own files are (see [`crate::skill_files`]).
/// It sits outside the chunk ceiling, which bounds the skill's own text; the
/// listing has caps of its own.
///
/// An offset that is not where a character starts is refused rather than
/// rounded, because rounding it would hand back text the caller did not ask
/// for and quietly disagree with the offset it will send next.
#[must_use]
pub fn skill_content(
    skill_name: &str,
    resource: &str,
    read: &SkillResourceRead,
    offset: usize,
    limits: &Limits,
    trailer: &str,
) -> SkillExecution {
    let file_limit = limits.get(Name::SkillFileBytes);
    if offset > read.text.len() || !read.text.is_char_boundary(offset) {
        return SkillExecution::Failure(SkillOutput {
            model_output: String::from("skill offset must be at a valid UTF-8 boundary within the selected resource"),
            ..SkillOutput::default()
        });
    }
    if offset == read.text.len() && read.is_partial() {
        return context_limit_failure(skill_file_blocked_marker(resource, read.observed_bytes, file_limit));
    }

    let chunk_limit = limits.get(Name::SkillChunkBytes);
    let remaining = &read.text[offset..];
    let chunk = line_safe_prefix(remaining, chunk_limit.effective_bytes());
    if !remaining.is_empty() && chunk.is_empty() {
        return context_limit_failure(skill_chunk_blocked_marker(
            skill_name,
            resource,
            remaining.len(),
            chunk_limit,
            offset,
        ));
    }

    let next_offset = offset + chunk.len();
    let chunk_truncated = next_offset < read.text.len();
    let file_blocked = next_offset == read.text.len() && read.is_partial();

    let mut model_output = String::new();
    write!(
        model_output,
        "<skill_content name=\"{}\" resource=\"{}\" offset=\"{offset}\" next_offset=\"{next_offset}\">\n{chunk}",
        ModelScalar::encode(skill_name),
        ModelScalar::encode(resource),
    )
    .expect(WRITE_CANNOT_FAIL);
    model_output.push_str(trailer);
    if chunk_truncated {
        write_skill_chunk_truncated_marker(&mut model_output, remaining.len(), chunk_limit, next_offset);
    } else if file_blocked {
        model_output.push('\n');
        write_skill_file_blocked_marker(&mut model_output, resource, read.observed_bytes, file_limit);
    }
    model_output.push_str("\n</skill_content>");

    let notice = if chunk_truncated {
        Some(skill_chunk_notice(
            skill_name,
            resource,
            remaining.len(),
            chunk_limit,
            next_offset,
        ))
    } else if file_blocked {
        Some(skill_file_blocked_notice(
            skill_name,
            resource,
            read.observed_bytes,
            file_limit,
        ))
    } else {
        None
    };

    SkillExecution::Loaded(SkillOutput {
        model_output,
        notice,
        diagnostic_notice: None,
        loaded_file: None,
    })
}

/// The markup for a whole resource read in one piece, `trailer` after its text.
///
/// Chunk limits apply only when somebody tightened them away from the compiled
/// default; a whole read that would have been refused in chunks is still
/// refused whole, because the person chose a lower ceiling on purpose.
#[must_use]
pub fn skill_whole_content(
    skill_name: &str,
    skill_path: &Path,
    resource: &str,
    read: &SkillResourceRead,
    limits: &Limits,
    primary_budget: OutputLimit,
    trailer: &str,
) -> SkillExecution {
    let file_limit = limits.get(Name::SkillFileBytes);
    let chunk_limit = limits.get(Name::SkillChunkBytes);
    if read.is_partial() {
        return context_limit_failure(skill_file_blocked_marker(resource, read.observed_bytes, file_limit));
    }
    if chunk_limit.source != LimitSource::CompiledDefault && read.text.len() > chunk_limit.effective_bytes() {
        return context_limit_failure(skill_chunk_blocked_marker(
            skill_name,
            resource,
            read.text.len(),
            chunk_limit,
            0,
        ));
    }

    let mut model_output = String::new();
    write!(
        model_output,
        "{CONTENT_NAME_PREFIX}{}\" location=\"{}\" resource=\"{}\" complete=\"true\">\n{}",
        ModelScalar::encode(skill_name),
        ModelScalar::encode(&skill_path.to_string_lossy()),
        ModelScalar::encode(resource),
        read.text,
    )
    .expect(WRITE_CANNOT_FAIL);
    model_output.push_str(trailer);
    model_output.push_str("\n</skill_content>");

    let tool = ToolName::new("skill").expect("`skill` names a tool");
    let prepared = ModelOutput::prepare(&tool, &model_output, primary_budget);
    if prepared.as_str().len() > primary_budget.max_bytes {
        return SkillExecution::Failure(SkillOutput {
            model_output: bounded_skill_error(
                &format!(
                    "Complete skill content exceeds max_tool_result_bytes ({} bytes). No complete instructions were loaded.",
                    primary_budget.max_bytes
                ),
                primary_budget,
            ),
            ..SkillOutput::default()
        });
    }

    let notice = (prepared.as_str() != model_output.as_str())
        .then(|| String::from("[context] Skill content was sanitized before delivery.\n"));
    SkillExecution::Loaded(SkillOutput {
        model_output: prepared.into_string(),
        notice,
        diagnostic_notice: None,
        loaded_file: None,
    })
}

/// Says the chunk stopped early and where the rest starts.
///
/// This names no skill, unlike the marker for a chunk that could not start at
/// all: the content it follows already carries the name, and repeating it is
/// bytes charged against the same ceiling that just ran out.
fn write_skill_chunk_truncated_marker(out: &mut String, observed_bytes: usize, limit: Resolved, next_offset: usize) {
    write!(
        out,
        "\n<context_limit name=\"skill_chunk_bytes\" action=\"truncated\" observed_bytes=\"{observed_bytes}\" effective_bytes=\"{}\" source=\"{}\" next_offset=\"{next_offset}\" override=\"--context-limit skill_chunk_bytes=BYTES|off\" />",
        limit.effective_bytes(),
        limit.source.label(),
    )
    .expect(WRITE_CANNOT_FAIL);
}

#[cfg(test)]
mod tests;
