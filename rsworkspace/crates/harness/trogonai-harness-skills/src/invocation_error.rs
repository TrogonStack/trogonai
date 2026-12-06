//! What the model is told when a name does not reach one skill.
//!
//! So every message is built the same way. The fixed words are measured first
//! and reserved; whatever budget is left goes to the caller's text; and when
//! even the fixed words do not fit, a shorter sentence that names nothing is
//! sent instead. The model is never left with a truncated instruction.

use trogonai_harness_text::ModelScalar;
use trogonai_harness_text::boundary::prefix_by_bytes;
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tooling::model_output::ModelOutput;
use trogonai_harness_types::ToolName;

use crate::contract::MAX_NAME_BYTES;
use crate::skill::Skill;

mod constants;
use constants::ELLIPSIS;

/// The message when no skill answers to a name.
#[must_use]
pub fn missing_skill(name: &str, limit: OutputLimit) -> String {
    bounded_identity_error(
        "Skill \"",
        name,
        "\" not found. Refresh available skills and retry with an advertised name.",
        "Skill not found. Refresh available skills and retry with an advertised name.",
        limit,
    )
}

/// The message when a name and a location were both given and nothing is there.
#[must_use]
pub fn exact_skill_not_found(name: &str, location: &str, limit: OutputLimit) -> String {
    bounded_identity_pair_error(
        "Skill \"",
        name,
        "\" was not found at advertised location \"",
        location,
        "\". Refresh available skills and retry with an advertised name and location.",
        "Skill was not found at the advertised location. Refresh available skills and retry with an advertised name and location.",
        limit,
    )
}

/// The message when the skill at that location goes by another name.
///
/// The catalog moved since the caller last read it, so the message says to
/// read it again rather than to guess at the new name.
#[must_use]
pub fn skill_location_mismatch(name: &str, location: &str, limit: OutputLimit) -> String {
    bounded_identity_pair_error(
        "Skill \"",
        name,
        "\" does not match the skill advertised at location \"",
        location,
        "\". Refresh available skills and retry with the advertised name and location.",
        "Skill name and location do not match one advertised skill. Refresh available skills and retry with the advertised name and location.",
        limit,
    )
}

/// The message when two roots define the same name.
///
/// It lists the locations to choose between, as many as fit, and says how many
/// it could not list. A list that silently stopped short would leave the model
/// choosing between locations it was never shown.
#[must_use]
pub fn ambiguous_skill(skills: &[Skill], name: &str, limit: OutputLimit) -> String {
    let max_bytes = limit.max_bytes;
    let matching = || skills.iter().filter(|skill| skill.name().as_str() == name);
    let match_count = matching().count();

    let mut out = String::from("Skill \"");
    out.push_str(ModelScalar::encode(name).as_str());
    out.push_str("\" is ambiguous. Retry with the name and one advertised location: ");

    let mut shown_count = 0usize;
    for skill in matching() {
        let mut choice = String::from("\"");
        choice.push_str(ModelScalar::encode(&skill.path().to_string_lossy()).as_str());
        choice.push('"');

        let omitted_count = match_count - (shown_count + 1);
        let suffix_len = ambiguous_suffix(omitted_count, max_bytes).len();
        let separator = if shown_count > 0 { ", " } else { "" };
        let prospective_len = out
            .len()
            .saturating_add(separator.len())
            .saturating_add(choice.len())
            .saturating_add(suffix_len);
        if prospective_len > max_bytes {
            break;
        }

        out.push_str(separator);
        out.push_str(&choice);
        shown_count += 1;
    }

    if shown_count == 0 {
        out = format!(
            "Requested skill name is ambiguous; all {match_count} advertised locations were omitted by the {max_bytes}-byte tool-result limit. Refresh available skills and retry with an advertised name and location."
        );
    } else {
        out.push_str(&ambiguous_suffix(match_count - shown_count, max_bytes));
    }
    bounded_skill_error(&out, limit)
}

/// How the ambiguity message ends, given what it could not show.
fn ambiguous_suffix(omitted_count: usize, max_bytes: usize) -> String {
    if omitted_count == 0 {
        return String::from(".");
    }
    let plural = if omitted_count == 1 { "" } else { "s" };
    format!(
        "; {omitted_count} additional advertised location{plural} omitted by the {max_bytes}-byte tool-result limit. Refresh available skills and retry with an advertised name and location."
    )
}

/// A sentence built around one caller-supplied value.
fn bounded_identity_error(prefix: &str, value: &str, suffix: &str, fallback: &str, limit: OutputLimit) -> String {
    let max_bytes = limit.max_bytes;
    let Some(fixed_len) = prefix.len().checked_add(suffix.len()) else {
        return bounded_skill_error(fallback, limit);
    };
    if fixed_len.saturating_add(ELLIPSIS.len()) >= max_bytes {
        return bounded_skill_error(fallback, limit);
    }

    let encoded = ModelScalar::encode(value);
    let encoded = encoded.as_str();
    let ellipsis_len = if encoded.len() > max_bytes - fixed_len {
        ELLIPSIS.len()
    } else {
        0
    };
    let kept = bounded_encoded_prefix(encoded, max_bytes - fixed_len - ellipsis_len);

    let mut out = String::from(prefix);
    out.push_str(kept);
    if kept.len() < encoded.len() {
        out.push_str(ELLIPSIS);
    }
    out.push_str(suffix);
    bounded_skill_error(&out, limit)
}

/// A sentence built around two caller-supplied values.
///
/// The name gets first claim on the budget, capped at what a name may be, so a
/// path long enough to fill the message on its own cannot push the name out of
/// it. Whatever the name leaves goes to the location.
fn bounded_identity_pair_error(
    prefix: &str,
    first: &str,
    middle: &str,
    second: &str,
    suffix: &str,
    fallback: &str,
    limit: OutputLimit,
) -> String {
    let max_bytes = limit.max_bytes;
    let Some(complete_fixed_len) = prefix
        .len()
        .checked_add(middle.len())
        .and_then(|fixed| fixed.checked_add(suffix.len()))
    else {
        return bounded_skill_error(fallback, limit);
    };
    let both_ellipses = ELLIPSIS.len() * 2;
    if complete_fixed_len.saturating_add(both_ellipses) >= max_bytes {
        return bounded_skill_error(fallback, limit);
    }

    let encoded_first = ModelScalar::encode(first);
    let encoded_first = encoded_first.as_str();
    let encoded_second = ModelScalar::encode(second);
    let encoded_second = encoded_second.as_str();

    let available = max_bytes - complete_fixed_len - both_ellipses;
    let first_budget = encoded_first.len().min(available.min(MAX_NAME_BYTES));
    let kept_first = bounded_encoded_prefix(encoded_first, first_budget);
    let kept_second = bounded_encoded_prefix(encoded_second, available - first_budget);

    let mut out = String::from(prefix);
    out.push_str(kept_first);
    if kept_first.len() < encoded_first.len() {
        out.push_str(ELLIPSIS);
    }
    out.push_str(middle);
    out.push_str(kept_second);
    if kept_second.len() < encoded_second.len() {
        out.push_str(ELLIPSIS);
    }
    out.push_str(suffix);
    bounded_skill_error(&out, limit)
}

/// The longest prefix of already-encoded text that fits and stays encoded.
///
/// Cutting on a character boundary is not enough here: `&amp;` cut after the
/// `&` leaves a bare ampersand that the reader decodes as the start of an
/// entity that never arrives. So a trailing unterminated entity goes too.
fn bounded_encoded_prefix(encoded: &str, max_bytes: usize) -> &str {
    let prefix = prefix_by_bytes(encoded, max_bytes);
    match prefix.rfind('&') {
        Some(ampersand) if !prefix[ampersand..].contains(';') => &prefix[..ampersand],
        _ => prefix,
    }
}

/// The message as a tool result, under the same treatment as any other.
///
/// Building the sentence to fit is not the same as it fitting: a value that
/// encoded to something longer than its budget, or a fallback longer than the
/// cap, still has to be clamped. Going through the shared path also masks the
/// message, because a name the model made up can be a credential it pasted.
pub(crate) fn bounded_skill_error(text: &str, limit: OutputLimit) -> String {
    let tool = ToolName::new("skill").expect("`skill` names a tool");
    ModelOutput::prepare(&tool, text, limit).as_str().to_owned()
}

#[cfg(test)]
mod tests;
