//! What discovery could not read, and how that is said out loud.
//!
//! A root that could not be read is worse than a candidate that was skipped,
//! because the number of skills behind it is unknown. The two scopes stay apart
//! for exactly that reason: one says "this skill is missing", the other says
//! "an unknown number of skills may be missing".

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use trogonai_harness_host::Tracer;
use trogonai_harness_text::write_escaped;

use crate::contract::{InvalidMetadataCause, MAX_FRONTMATTER_BYTES, SkillSource};
use crate::prompt_section::BoundedScalar;

mod constants;
pub(crate) use constants::RESOURCE_TRIMMED;
use constants::TRACE_SCOPE;
pub use constants::{DIAGNOSTIC_NOTICE_ITEM_COUNT, DIAGNOSTIC_PATH_MAX_BYTES, SKILL_FILE_NAME};

/// Why one thing discovery looked at could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillDiagnosticCause {
    /// The frontmatter parsed and said something unusable.
    InvalidMetadata(InvalidMetadataCause),
    /// The host refused the read, or what was there is not a regular file.
    Unreadable,
    /// The frontmatter does not close inside [`MAX_FRONTMATTER_BYTES`].
    Oversized,
    /// A linked candidate could not be resolved inside its read authority.
    LinkedCandidateUnavailable,
}

/// Whether a whole root or a single candidate was lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillDiagnosticScope {
    /// A skills root, so an unknown number of skills are missing.
    Root,
    /// One candidate directory, so exactly one skill is missing.
    Candidate,
}

/// One thing discovery could not turn into a skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillDiagnostic {
    /// What was being read.
    pub path: PathBuf,
    /// Which root's convention it belonged to.
    pub source: SkillSource,
    /// Whether a root or a candidate was lost.
    pub scope: SkillDiagnosticScope,
    /// Why it was lost.
    pub cause: SkillDiagnosticCause,
}

impl SkillDiagnostic {
    /// Records a lost root or candidate.
    #[must_use]
    pub fn new(
        path: impl Into<PathBuf>,
        source: SkillSource,
        scope: SkillDiagnosticScope,
        cause: SkillDiagnosticCause,
    ) -> Self {
        Self {
            path: path.into(),
            source,
            scope,
            cause,
        }
    }
}

/// The notice a person reads, or nothing when discovery lost nothing.
///
/// `trace_log_path` is where the full list went. When there is no log, the
/// notice says how to turn one on instead, because "4 of 27 shown" with no way
/// to see the other 23 is a dead end.
#[must_use]
pub fn diagnostic_summary(diagnostics: &[SkillDiagnostic], trace_log_path: Option<&Path>) -> Option<String> {
    if diagnostics.is_empty() {
        return None;
    }
    let mut out = String::from("skill discovery warning: ");
    let shown_count = diagnostics.len().min(DIAGNOSTIC_NOTICE_ITEM_COUNT);
    for (index, diagnostic) in diagnostics[..shown_count].iter().enumerate() {
        if index > 0 {
            out.push_str("; ");
        }
        match diagnostic.scope {
            SkillDiagnosticScope::Root => {
                out.push_str("inventory incomplete because root \"");
                write_bounded_path(&mut out, &diagnostic.path);
                out.push_str(
                    "\" could not be read, so an unknown number of skills may be missing; fix access to the root and reload skills",
                );
            }
            SkillDiagnosticScope::Candidate => {
                out.push_str("candidate \"");
                write_bounded_path(&mut out, &diagnostic.path);
                out.push_str("\" was skipped because ");
                write_cause(&mut out, diagnostic.cause);
            }
        }
    }
    let omitted = diagnostics.len() - shown_count;
    if omitted > 0 {
        let plural = if omitted == 1 { "" } else { "s" };
        let _ = write!(out, "; {omitted} additional diagnostic{plural} omitted");
    }
    match trace_log_path {
        Some(path) => {
            out.push_str("; see \"");
            write_escaped(&mut out, &path.to_string_lossy());
            out.push_str("\" for details");
        }
        None => out.push_str("; relaunch with TROGONAI_AGENT_TRACE=1 to write a trace log"),
    }
    Some(out)
}

/// Records every diagnostic in the trace log, where the notice says to look.
pub fn trace_diagnostics(tracer: &Tracer, surface: &str, diagnostics: &[SkillDiagnostic]) {
    if !tracer.scope_enabled(TRACE_SCOPE) {
        return;
    }
    for diagnostic in diagnostics {
        let path = diagnostic.path.to_string_lossy();
        let mut escaped = String::new();
        write_escaped(&mut escaped, &path);
        let (kind, cause) = match diagnostic.cause {
            SkillDiagnosticCause::InvalidMetadata(cause) => ("invalid_metadata", cause.tag_name()),
            SkillDiagnosticCause::Unreadable => ("io", "unreadable"),
            SkillDiagnosticCause::Oversized => ("io", "oversized"),
            SkillDiagnosticCause::LinkedCandidateUnavailable => ("io", "linked_candidate_unavailable"),
        };
        tracer.write_log(
            TRACE_SCOPE,
            format_args!(
                "discovery_diagnostic surface={surface} source={} scope={} kind={kind} cause={cause} path=\"{escaped}\" path_bytes={}",
                diagnostic.source.tag_name(),
                diagnostic.scope.tag_name(),
                path.len(),
            ),
        );
    }
}

/// Whether a resource path names the skill's own metadata file.
///
/// A skill's instructions are already loaded by the time it can ask for a
/// resource, so a request for `SKILL.md` is a request to load them twice. The
/// answer is `false` for anything with a directory part, because a nested
/// `SKILL.md` belongs to a different skill.
#[must_use]
pub fn resource_is_skill_file(resource: &str) -> bool {
    let trimmed = resource.trim_matches(RESOURCE_TRIMMED);
    if trimmed.is_empty() || Path::new(trimmed).is_absolute() {
        return false;
    }
    let mut segments = resource_segments(trimmed);
    segments.next() == Some(SKILL_FILE_NAME) && segments.next().is_none()
}

/// A resource path a skill may not be read through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a skill resource path must be relative and name no directory above itself")]
pub struct InvalidResourcePathError;

/// The former name of [`InvalidResourcePathError`].
pub type InvalidResourcePath = InvalidResourcePathError;

/// The names a resource path walks through, from the skill's own directory.
///
/// An absolute path is refused because it names somewhere the skill was never
/// given, and `.` or `..` is refused as a whole segment rather than trimmed,
/// because a path that climbs is a path asking for something else. A name that
/// merely begins with a dot is a file like any other.
///
/// # Errors
///
/// Returns [`InvalidResourcePathError`] when the path is empty, absolute, or names
/// a segment that is `.` or `..`.
pub fn skill_resource_segments(resource: &str) -> Result<Vec<&str>, InvalidResourcePathError> {
    let trimmed = resource.trim_matches(RESOURCE_TRIMMED);
    if trimmed.is_empty() || Path::new(trimmed).is_absolute() {
        return Err(InvalidResourcePathError);
    }

    let segments: Vec<&str> = resource_segments(trimmed).collect();
    if segments.is_empty() || segments.iter().any(|segment| matches!(*segment, "." | "..")) {
        return Err(InvalidResourcePathError);
    }
    Ok(segments)
}

/// The components of a resource path, on either separator.
///
/// Both separators split, on every platform, because the path came out of a
/// skill file rather than off the host: a skill written on Windows names its
/// resources with backslashes, and the segment checks have to see them as
/// segments rather than as one name containing a stray character.
pub(crate) fn resource_segments(path: &str) -> impl Iterator<Item = &str> {
    path.split(['/', '\\']).filter(|segment| !segment.is_empty())
}

impl SkillDiagnosticCause {
    /// Why a candidate was skipped and how to fix it, in the words the
    /// discovery notice uses after "was skipped because".
    #[must_use]
    pub fn reason(self) -> String {
        let mut out = String::new();
        write_cause(&mut out, self);
        out
    }
}

impl SkillDiagnosticScope {
    /// The scope as it is written in a trace line.
    #[must_use]
    pub const fn tag_name(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Candidate => "candidate",
        }
    }
}

impl InvalidMetadataCause {
    /// The cause as it is written in a notice and a trace line.
    ///
    /// They are part of the observable output and a person greps for them, which is why they
    /// are spelled out here instead of being derived from the Rust variant names.
    #[must_use]
    pub const fn tag_name(self) -> &'static str {
        match self {
            Self::MissingClosingDelimiter => "missing_closing_delimiter",
            Self::MissingName => "missing_name",
            Self::DuplicateRecognizedKey => "duplicate_recognized_key",
            Self::InvalidName => "invalid_name",
            Self::NameTooLong => "name_too_long",
            Self::DescriptionTooLong => "description_too_long",
            Self::MalformedQuote => "malformed_quote",
            Self::UnsupportedMultiline => "unsupported_multiline",
            Self::InvalidUtf8 => "invalid_utf8",
            Self::ControlByte => "control_byte",
        }
    }
}

impl SkillSource {
    /// The source as it is written in a trace line.
    #[must_use]
    pub const fn tag_name(self) -> &'static str {
        match self {
            Self::WorkspaceTrogonai => "workspace_trogonai",
            Self::WorkspaceShared => "workspace_shared",
            Self::WorkspaceOpencode => "workspace_opencode",
            Self::WorkspaceCodex => "workspace_codex",
            Self::WorkspaceClaude => "workspace_claude",
            Self::WorkspaceAgents => "workspace_agents",
            Self::WorkspaceClaw => "workspace_claw",
            Self::GlobalTrogonai => "global_trogonai",
            Self::GlobalOpencode => "global_opencode",
            Self::GlobalCodex => "global_codex",
            Self::GlobalClaude => "global_claude",
            Self::GlobalAgents => "global_agents",
            Self::GlobalClaw => "global_claw",
        }
    }
}

fn write_cause(out: &mut String, cause: SkillDiagnosticCause) {
    match cause {
        SkillDiagnosticCause::InvalidMetadata(cause) => {
            let _ = write!(
                out,
                "its metadata is invalid ({}); use one safe name and an optional inline description or a >, >-, or | block, then reload skills",
                cause.tag_name(),
            );
        }
        SkillDiagnosticCause::Unreadable => out.push_str(
            "SKILL.md is unreadable or not a regular file; fix the file type or access, then reload skills",
        ),
        SkillDiagnosticCause::Oversized => {
            let _ = write!(
                out,
                "its frontmatter exceeds the supported {MAX_FRONTMATTER_BYTES}-byte metadata header; shorten the name/description header, then reload skills",
            );
        }
        SkillDiagnosticCause::LinkedCandidateUnavailable => out.push_str(
            "its linked skill directory could not be resolved to an authorized readable directory; repair or remove the link, or authorize its external location, then reload skills",
        ),
    }
}

/// A path inside a notice, encoded, bounded, and marked when it was cut.
///
/// The path is whatever was on disk, so it is markup-encoded for the same
/// reason a description is: the notice travels into the prompt beside it.
fn write_bounded_path(out: &mut String, path: &Path) {
    let bounded = BoundedScalar::encode(&path.to_string_lossy(), DIAGNOSTIC_PATH_MAX_BYTES);
    out.push_str(&bounded.text);
    if bounded.was_cut() {
        out.push_str("...");
    }
}

#[cfg(test)]
mod tests;
