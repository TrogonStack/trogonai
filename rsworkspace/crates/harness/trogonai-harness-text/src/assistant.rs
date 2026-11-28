//! Trimming the model's own preamble.

use crate::ascii::contains_ignore_case;

const TRIMMED: [char; 4] = [' ', '\r', '\n', '\t'];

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
mod tests {
    use super::*;

    #[test]
    fn a_first_line_introduction_is_dropped() {
        assert_eq!(
            sanitize_assistant_text(" \tI'm Trogonai, your local coding assistant.\n\n  Here is the answer.\n"),
            "Here is the answer."
        );
    }

    #[test]
    fn an_introduction_with_nothing_after_it_survives() {
        let only = "I'm Trogonai, your local coding assistant.";
        assert_eq!(sanitize_assistant_text(only), only);
    }

    #[test]
    fn ordinary_text_is_only_trimmed() {
        assert_eq!(sanitize_assistant_text("\n first\nsecond \n"), "first\nsecond");
    }

    #[test]
    fn blank_input_stays_blank() {
        assert_eq!(sanitize_assistant_text(" \n\t "), "");
    }

    #[test]
    fn trimming_is_limited_to_the_four_contract_bytes() {
        for input in ["\u{a0}ordinary text\u{a0}", "\u{b}ordinary text\u{b}"] {
            assert_eq!(
                sanitize_assistant_text(input),
                input,
                "Unicode and ASCII whitespace outside the Zig trim set must survive"
            );
        }
    }
}
