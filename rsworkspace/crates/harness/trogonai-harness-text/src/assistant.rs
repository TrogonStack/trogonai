//! Trimming the model's own preamble.

use crate::ascii::contains_ignore_case;

mod constants;
use constants::TRIMMED;

/// Drops a leading self-introduction from assistant text.
///
/// Models trained to open with "I'm Trogonai, your local coding assistant" say it again
/// on every turn, where it is noise the user already knows. Only a first line
/// followed by more content is removed: a reply that is nothing but the
/// introduction is left alone, because dropping it would leave nothing at all.
#[must_use]
pub fn sanitize_assistant_text(text: &str) -> &str {
    let trimmed = text.trim_matches(|c| TRIMMED.contains(&c));
    if trimmed.is_empty() {
        return trimmed;
    }

    let Some(first_break) = trimmed.find('\n') else {
        return trimmed;
    };
    let first_line = trimmed[..first_break].trim_matches(|c| TRIMMED.contains(&c));

    let is_intro = contains_ignore_case(first_line, "i'm trogonai")
        || contains_ignore_case(first_line, "i am trogonai")
        || contains_ignore_case(first_line, "local coding assistant");
    if !is_intro {
        return trimmed;
    }

    trimmed[first_break + 1..].trim_start_matches(|c| TRIMMED.contains(&c))
}

#[cfg(test)]
mod tests;
