//! Command lexer properties: the two lexing entry points agree on which
//! commands are valid, tokens keep their place, and values survive requoting.

use arbitrary::Arbitrary;
use trogonai_harness_permissions::command_lex::{pipe_segments, tokenize_argv};

use crate::command_text::{Fragment, command};

const FRAGMENTS: &[&str] = &[
    " ", "\t", "a", "-x", "=", "'", "\"", "\\", "\\ ", "''", "\"\"", "|", "||", "&", "&&", ";", "(", ")", ">", ">>",
    "<", "2>&1", "&>", "<<<", ">|", "$", "`", "#", "\n", "\r", "\u{e9}", "\0",
];

#[derive(Debug, Clone, Arbitrary)]
pub struct Input {
    fragments: Vec<Fragment>,
}

fn single_quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Lexing a command keeps every token in place, agrees with `pipe_segments`
/// on which commands are valid, and gives the same values when each one is
/// lexed again in single quotes.
pub fn lexing_is_consistent_and_round_trips_through_quoting(input: &str) {
    let tokens = match tokenize_argv(input) {
        Ok(tokens) => tokens,
        Err(_) => {
            assert!(pipe_segments(input).is_err());
            return;
        }
    };
    assert!(pipe_segments(input).is_ok());

    let mut previous_end = 0;
    for token in &tokens {
        assert!(previous_end <= token.start && token.start < token.end && token.end <= input.len());
        assert_eq!(&input[token.start..token.end], token.raw);
        previous_end = token.end;
    }

    let requoted = tokens
        .iter()
        .map(|token| single_quoted(&token.value))
        .collect::<Vec<_>>()
        .join(" ");
    let again = tokenize_argv(&requoted).expect("single quoted values lex");
    assert_eq!(tokens.len(), again.len());
    for (original, round_trip) in tokens.iter().zip(&again) {
        assert_eq!(original.value, round_trip.value);
        assert!(round_trip.quoted);
    }
}

pub fn check(input: &Input) {
    lexing_is_consistent_and_round_trips_through_quoting(&command(&input.fragments, FRAGMENTS, 25, 8));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_and_operators_round_trip() {
        for command in [
            "ls -x 'a b' \"c d\" | grep \\ x",
            "echo it'\\''s && x=1 y='2 3' > out",
            "",
            "'",
            "a\\",
        ] {
            lexing_is_consistent_and_round_trips_through_quoting(command);
        }
    }

    #[test]
    fn seeds_pass_every_property() {
        crate::seeds::replay("command_lex", check);
    }
}
