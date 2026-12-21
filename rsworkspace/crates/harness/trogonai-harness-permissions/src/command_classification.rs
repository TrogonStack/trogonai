//! Reading a command line well enough to say what it actually runs.

use crate::command_lex;

/// A whitespace-delimited run of a command, and where it sat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token<'a> {
    /// The token itself.
    pub text: &'a str,
    /// Byte offset of the token's first byte.
    pub start: usize,
    /// Byte offset one past the token's last byte.
    pub end: usize,
}

/// Whether a grant for this command has to keep the whole command text.
///
/// A shell, a delegator and a privilege prefix all decide at run time what they
/// execute, so the first word of the command is not the name of what it does.
#[must_use]
pub fn command_requires_literal_pattern(token: &str) -> bool {
    command_hides_base_token(token)
}

fn command_hides_base_token(token: &str) -> bool {
    is_shell_command(token) || is_delegating_command(token) || is_privilege_prefix(token)
}

fn is_shell_command(token: &str) -> bool {
    matches!(
        token,
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "csh" | "tcsh" | "fish" | "cmd" | "powershell" | "pwsh"
    )
}

fn is_delegating_command(token: &str) -> bool {
    matches!(
        token,
        "env" | "xargs" | "nice" | "stdbuf" | "unbuffer" | "nohup" | "timeout" | "time"
    )
}

fn is_privilege_prefix(token: &str) -> bool {
    matches!(token, "sudo" | "doas" | "su")
}

fn is_safe_env_command(token: &str) -> bool {
    token == "env"
}

fn is_safe_priority_prefix(token: &str) -> bool {
    token == "nice"
}

fn is_safe_stdio_prefix(token: &str) -> bool {
    token == "stdbuf"
}

fn is_safe_passthrough_prefix(token: &str) -> bool {
    matches!(token, "unbuffer" | "nohup" | "time")
}

fn is_safe_timeout_prefix(token: &str) -> bool {
    token == "timeout"
}

/// The first word that names what runs, when the command says so plainly.
///
/// A newline anywhere means the text is more than one command, and the first
/// word of the first one does not name the rest.
#[must_use]
pub fn base_command_token(command: &str) -> Option<&str> {
    if command.contains('\n') {
        return None;
    }

    let mut cursor = skip_whitespace(command, 0);
    while let Some(token) = next_token(command, cursor) {
        if is_env_assignment(token.text) {
            if !command_lex::is_safe_env_assignment(token.text) {
                return None;
            }
            cursor = word_end(command, token.start)?;
            continue;
        }

        if command_hides_base_token(token.text) {
            return None;
        }
        if !is_accepted_command_identifier(token.text) {
            return None;
        }
        return Some(token.text);
    }
    None
}

/// The command with only the prefixes that provably pass through peeled off.
///
/// Anything unaccounted for hands the whole command back, so an unrecognised
/// wrapper is analysed rather than skipped.
#[must_use]
pub fn analysis_command_tail(command: &str) -> &str {
    let mut cursor = skip_whitespace(command, 0);
    let mut peeled = false;

    while let Some(token) = next_token(command, cursor) {
        if is_env_assignment(token.text) {
            if !command_lex::is_safe_env_assignment(token.text) {
                return command;
            }
            let Some(end) = word_end(command, token.start) else {
                return command;
            };
            cursor = end;
            peeled = true;
            continue;
        }

        if is_safe_env_command(token.text) {
            let Some(env_arg) = next_token(command, token.end) else {
                return command;
            };
            if !is_env_assignment(env_arg.text) || !command_lex::is_safe_env_assignment(env_arg.text) {
                return command;
            }
            let Some(end) = word_end(command, env_arg.start) else {
                return command;
            };
            cursor = end;
            peeled = true;
            continue;
        }

        if is_safe_priority_prefix(token.text) {
            cursor = skip_nice_args(command, token.end);
            peeled = true;
            continue;
        }
        if is_safe_stdio_prefix(token.text) {
            cursor = skip_stdbuf_args(command, token.end);
            peeled = true;
            continue;
        }
        if is_safe_passthrough_prefix(token.text) {
            cursor = token.end;
            peeled = true;
            continue;
        }
        if is_safe_timeout_prefix(token.text) {
            let Some(duration) = next_token(command, token.end) else {
                return command;
            };
            if !is_timeout_duration(duration.text) {
                return command;
            }
            cursor = duration.end;
            peeled = true;
            continue;
        }

        return &command[token.start..];
    }

    if peeled { &command[cursor..] } else { command }
}

/// The segment whose exit code the shell reports, when one can be named.
///
/// Under `sh` list semantics the status of `a; b` and `a | b` is the status of
/// the last one, so the segment after the final separator is the one that
/// decided. `&&`, `||` and `&` make the status depend on what ran, so there is
/// no single segment to name and this declines rather than guessing.
#[must_use]
pub fn terminal_exit_segment(command: &str) -> Option<&str> {
    if command.trim_matches(WHITESPACE).is_empty() {
        return None;
    }

    let bytes = command.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut segment_start = 0;

    for (index, &ch) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == b'\\' && !in_single {
            escaped = true;
            continue;
        }
        if ch == b'\'' && !in_double {
            in_single = !in_single;
            continue;
        }
        if ch == b'"' && !in_single {
            in_double = !in_double;
            continue;
        }
        if in_single || in_double {
            continue;
        }

        match ch {
            b'&' => return None,
            b'|' => {
                if bytes.get(index + 1) == Some(&b'|') {
                    return None;
                }
                segment_start = index + 1;
            }
            b';' | b'\n' => segment_start = index + 1,
            _ => {}
        }
    }

    if in_single || in_double {
        return None;
    }
    let segment = command[segment_start..].trim_matches(WHITESPACE);
    if segment.is_empty() { None } else { Some(segment) }
}

/// The offset of the first byte at or after `start` that is not whitespace.
#[must_use]
pub fn skip_whitespace(input: &str, start: usize) -> usize {
    let bytes = input.as_bytes();
    let mut cursor = start;
    while cursor < bytes.len() && is_whitespace(bytes[cursor]) {
        cursor += 1;
    }
    cursor
}

/// The next whitespace-delimited token at or after `start`.
#[must_use]
pub fn next_token(input: &str, start: usize) -> Option<Token<'_>> {
    let bytes = input.as_bytes();
    let token_start = skip_whitespace(input, start);
    if token_start >= bytes.len() {
        return None;
    }
    let mut token_end = token_start;
    while token_end < bytes.len() && !is_whitespace(bytes[token_end]) {
        token_end += 1;
    }
    Some(Token {
        text: &input[token_start..token_end],
        start: token_start,
        end: token_end,
    })
}

/// Where the shell word that starts at `start` ends, reading quotes,
/// backslash escapes, and `$(...)`, `${...}`, `$'...'` and backquoted
/// substitutions as the shell does, or `None` when one is never closed or the
/// input ends in a backslash. [`next_token`] splits only on whitespace, so for
/// `CI='x ls' rm` or `X=$(date +%s) rm` it would stop inside the value.
#[must_use]
pub fn word_end(input: &str, start: usize) -> Option<usize> {
    shell_text_end(input.as_bytes(), start, ShellText::Word, 0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShellText {
    Word,
    DoubleQuote,
    Command,
    Parameter,
    Backquote,
}

mod constants;
use constants::{MAX_SHELL_NESTING, WHITESPACE};

fn shell_text_end(bytes: &[u8], start: usize, text: ShellText, depth: usize) -> Option<usize> {
    if depth > MAX_SHELL_NESTING {
        return None;
    }
    let mut parens = 0_usize;
    let mut i = start;
    while i < bytes.len() {
        let ch = bytes[i];
        match text {
            ShellText::Word if is_whitespace(ch) => return Some(i),
            ShellText::DoubleQuote if ch == b'"' => return Some(i + 1),
            ShellText::Parameter if ch == b'}' => return Some(i + 1),
            ShellText::Backquote if ch == b'`' => return Some(i + 1),
            ShellText::Command if ch == b')' => {
                if parens == 0 {
                    return Some(i + 1);
                }
                parens -= 1;
            }
            ShellText::Command if ch == b'(' => parens += 1,
            _ => {}
        }
        if ch == b'\\' {
            if i + 1 >= bytes.len() {
                return None;
            }
            i += 2;
            continue;
        }
        if text == ShellText::Backquote {
            i += 1;
            continue;
        }
        let next = bytes.get(i + 1).copied();
        let in_double = text == ShellText::DoubleQuote;
        i = if ch == b'\'' && !in_double {
            bytes[i + 1..].iter().position(|b| *b == b'\'')? + i + 2
        } else if ch == b'$' && next == Some(b'\'') && !in_double {
            ansi_c_quote_end(bytes, i + 2)?
        } else if ch == b'$' && next == Some(b'(') {
            shell_text_end(bytes, i + 2, ShellText::Command, depth + 1)?
        } else if ch == b'$' && next == Some(b'{') {
            shell_text_end(bytes, i + 2, ShellText::Parameter, depth + 1)?
        } else if ch == b'`' {
            shell_text_end(bytes, i + 1, ShellText::Backquote, depth + 1)?
        } else if ch == b'"' {
            shell_text_end(bytes, i + 1, ShellText::DoubleQuote, depth + 1)?
        } else {
            i + 1
        };
    }
    (text == ShellText::Word).then_some(i)
}

fn ansi_c_quote_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 1,
            b'\'' => return Some(i + 1),
            _ => {}
        }
        i += 1;
    }
    None
}

const fn is_whitespace(ch: u8) -> bool {
    matches!(ch, b' ' | b'\t' | b'\r' | b'\n')
}

/// Whether a token is `NAME=value` rather than a word.
#[must_use]
pub fn is_env_assignment(token: &str) -> bool {
    let Some(eq) = token.find('=') else {
        return false;
    };
    if eq == 0 {
        return false;
    }
    is_env_name(&token[..eq])
}

fn is_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !first.is_ascii_uppercase() && first != b'_' {
        return false;
    }
    bytes.all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == b'_')
}

fn is_accepted_command_identifier(token: &str) -> bool {
    if token == "[" {
        return true;
    }
    if token.is_empty() {
        return false;
    }

    let bytes = token.as_bytes();
    let mut saw_letter = false;
    let mut prev_hyphen = false;
    for (index, &ch) in bytes.iter().enumerate() {
        if ch.is_ascii_lowercase() {
            saw_letter = true;
            prev_hyphen = false;
            continue;
        }
        if ch.is_ascii_digit() {
            prev_hyphen = false;
            continue;
        }
        if ch == b'-' {
            if index == 0 || index + 1 == bytes.len() || prev_hyphen {
                return false;
            }
            prev_hyphen = true;
            continue;
        }
        return false;
    }
    saw_letter
}

fn skip_nice_args(command: &str, start: usize) -> usize {
    let Some(first) = next_token(command, start) else {
        return start;
    };
    if first.text == "-n" {
        return match next_token(command, first.end) {
            Some(value) => value.end,
            None => start,
        };
    }
    if first.text.starts_with('-') && first.text.as_bytes().get(1).is_some_and(u8::is_ascii_digit) {
        return first.end;
    }
    start
}

fn skip_stdbuf_args(command: &str, start: usize) -> usize {
    let mut cursor = start;
    while let Some(token) = next_token(command, cursor) {
        if !token.text.starts_with('-') {
            break;
        }
        cursor = token.end;
    }
    cursor
}

fn is_timeout_duration(token: &str) -> bool {
    let bytes = token.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_digit) {
        return false;
    }
    let mut saw_digit = false;
    let mut saw_dot = false;
    for (index, &ch) in bytes.iter().enumerate() {
        if ch.is_ascii_digit() {
            saw_digit = true;
            continue;
        }
        if ch == b'.' && !saw_dot && index + 1 < bytes.len() {
            saw_dot = true;
            continue;
        }
        if index + 1 == bytes.len() && matches!(ch, b's' | b'm' | b'h' | b'd') {
            return saw_digit;
        }
        return false;
    }
    saw_digit
}

#[cfg(test)]
mod tests;
