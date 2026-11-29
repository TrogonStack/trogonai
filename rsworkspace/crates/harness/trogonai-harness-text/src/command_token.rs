//! Deciding whether a typed line invokes a command.
//!
//! Only a space and a tab count as blank here, and only after the token. A
//! newline does not: a line that ended is not a line with a trailing space, and
//! treating them alike would let a pasted block invoke a command its author
//! never typed.

mod constants;
use constants::BLANKS;

/// Whether `input` is exactly `token`, trailing blanks aside.
#[must_use]
pub fn invokes(input: &str, token: &str) -> bool {
    input == token || input.trim_end_matches(BLANKS) == token
}

/// Whether `input` begins with `token` as a whole word.
///
/// A token has to end at a blank or at the end of the line, so `/models` is not
/// an invocation of `/model` and the longer of two overlapping commands can be
/// told apart from the shorter one.
#[must_use]
pub fn invokes_with_arguments(input: &str, token: &str) -> bool {
    let Some(rest) = input.strip_prefix(token) else {
        return false;
    };
    rest.is_empty() || rest.starts_with(BLANKS)
}

#[cfg(test)]
mod tests;
