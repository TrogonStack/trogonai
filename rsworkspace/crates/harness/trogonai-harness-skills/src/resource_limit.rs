//! Saying that a skill's own files were cut short, twice over.
//!
//! So every cut is said twice. To the model as a marker in the content, so it
//! knows to ask for the rest; and to the person as a notice naming the flag
//! that raises the ceiling, because the model cannot change a limit and the
//! person cannot see the marker.

use std::fmt::Write as _;

use trogonai_harness_config::context_limits::Resolved;
use trogonai_harness_text::ModelScalar;

use crate::WRITE_CANNOT_FAIL;

/// The marker saying a chunk request began past what the file limit allows.
///
/// The offset is quoted back because the request named one, and a model that
/// cannot see which offset was refused has no way to pick a smaller one.
#[must_use]
pub fn skill_chunk_blocked_marker(
    skill_name: &str,
    resource: &str,
    observed_bytes: usize,
    limit: Resolved,
    offset: usize,
) -> String {
    let mut out = String::from("<context_limit name=\"skill_chunk_bytes\" action=\"blocked\" skill=\"");
    write!(out, "{}", ModelScalar::encode(skill_name)).expect(WRITE_CANNOT_FAIL);
    out.push_str("\" resource=\"");
    write!(out, "{}", ModelScalar::encode(resource)).expect(WRITE_CANNOT_FAIL);
    write!(
        out,
        "\" observed_bytes=\"{observed_bytes}\" effective_bytes=\"{}\" source=\"{}\" offset=\"{offset}\" override=\"--context-limit skill_chunk_bytes=BYTES|off\" />",
        limit.effective_bytes(),
        limit.source.label(),
    )
    .expect(WRITE_CANNOT_FAIL);
    out
}

/// The marker saying the rest of a file will not be read at any offset.
///
/// Written into a caller's buffer, because it also ends content that was
/// otherwise complete: the last chunk that fits, followed by the reason there
/// is no chunk after it.
pub fn write_skill_file_blocked_marker(out: &mut String, resource: &str, observed_bytes: usize, limit: Resolved) {
    out.push_str("<context_limit name=\"skill_file_bytes\" action=\"blocked_remainder\" observed_bytes=\"");
    write!(
        out,
        "{observed_bytes}\" effective_bytes=\"{}\" source=\"{}\" resource=\"",
        limit.effective_bytes(),
        limit.source.label(),
    )
    .expect(WRITE_CANNOT_FAIL);
    write!(out, "{}", ModelScalar::encode(resource)).expect(WRITE_CANNOT_FAIL);
    out.push_str("\" override=\"--context-limit skill_file_bytes=BYTES|off\" />");
}

/// The same marker, on its own, when there is no content to end.
#[must_use]
pub fn skill_file_blocked_marker(resource: &str, observed_bytes: usize, limit: Resolved) -> String {
    let mut out = String::new();
    write_skill_file_blocked_marker(&mut out, resource, observed_bytes, limit);
    out
}

/// What the person is told when a file's remainder is out of reach.
#[must_use]
pub fn skill_file_blocked_notice(skill_name: &str, resource: &str, observed_bytes: usize, limit: Resolved) -> String {
    let mut out = resource_notice_opening(skill_name, resource);
    write!(
        out,
        "\" remainder blocked: observed={observed_bytes} bytes effective={} bytes source={}; override with --context-limit skill_file_bytes=BYTES|off",
        limit.effective_bytes(),
        limit.source.label(),
    )
    .expect(WRITE_CANNOT_FAIL);
    out
}

/// What the person is told when a chunk stopped short of the file's end.
///
/// It names the offset to continue from as well as the flag, because carrying
/// on is the cheaper of the two answers and the person may not want either
/// limit changed.
#[must_use]
pub fn skill_chunk_notice(
    skill_name: &str,
    resource: &str,
    observed_bytes: usize,
    limit: Resolved,
    next_offset: usize,
) -> String {
    let mut out = resource_notice_opening(skill_name, resource);
    write!(
        out,
        "\" truncated: observed={observed_bytes} bytes effective={} bytes source={}; continue with offset={next_offset} or override with --context-limit skill_chunk_bytes=BYTES|off",
        limit.effective_bytes(),
        limit.source.label(),
    )
    .expect(WRITE_CANNOT_FAIL);
    out
}

/// How both notices name the file they are about.
///
/// The skill's name and the resource path both came out of a workspace, so both
/// are encoded even here: a notice reaches a terminal, and a name carrying an
/// escape sequence would be read by it rather than shown.
fn resource_notice_opening(skill_name: &str, resource: &str) -> String {
    let mut out = String::from("[context] skill resource \"");
    write!(out, "{}", ModelScalar::encode(skill_name)).expect(WRITE_CANNOT_FAIL);
    out.push('/');
    write!(out, "{}", ModelScalar::encode(resource)).expect(WRITE_CANNOT_FAIL);
    out
}

#[cfg(test)]
mod tests;
