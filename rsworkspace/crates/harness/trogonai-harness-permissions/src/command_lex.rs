//! Shell command lexing, as much of it as an admission decision needs.
//!
//! This is deliberately not a shell. It splits a command line into pipe
//! segments and argv tokens, reports the shape of any redirection it finds, and
//! peels off the process wrappers that stand between the command line and the
//! program actually being run. What it cannot account for it refuses to
//! classify, so [`unsafe_compound_indicator`] answering `true` is the signal
//! that a real parser is required and no admission may be inferred here.

mod constants;
use constants::{VALUE_IS_UTF8, WHITESPACE};

/// Why a command line could not be lexed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LexError {
    /// The command contains a NUL byte, which no argument can carry.
    #[error("the command contains a nul byte")]
    EmbeddedNul,
    /// A backslash ends the command with nothing to escape.
    #[error("the command ends in an unfinished escape")]
    MalformedEscape,
    /// A quote is opened and never closed.
    #[error("the command has an unbalanced quote")]
    UnbalancedQuote,
}

/// One stage of a pipeline, trimmed of surrounding whitespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PipeSegment<'command> {
    /// The segment's text.
    pub text: &'command str,
    /// Byte offset of the segment's first byte in the whole command.
    pub start: usize,
    /// Byte offset one past the segment's last byte.
    pub end: usize,
}

/// One argv word or shell operator, with the bytes it was written as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgvToken<'command> {
    /// Exactly what the command line contained, quoting included.
    pub raw: &'command str,
    /// What the token means once quoting and escapes are resolved.
    pub value: String,
    /// Byte offset of the token's first byte in the whole command.
    pub start: usize,
    /// Byte offset one past the token's last byte.
    pub end: usize,
    /// Whether any part of the token was quoted.
    pub quoted: bool,
}

/// What a redirection operator does with the path that follows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirectionKind {
    /// The path is opened for reading.
    ReadPath,
    /// The path is opened for writing.
    WritePath,
    /// The path is opened for both.
    ReadWritePath,
    /// The operator does not name a path this layer can reason about.
    Unsupported,
}

#[derive(Debug, Clone, Copy, Default)]
struct ShellScan {
    in_single: bool,
    in_double: bool,
    escaped: bool,
}

impl ShellScan {
    fn unquoted(&mut self, input: &[u8], index: usize) -> Result<Option<u8>, LexError> {
        let ch = input[index];
        if self.escaped {
            self.escaped = false;
            return Ok(None);
        }
        if ch == b'\\' && !self.in_single {
            if index + 1 >= input.len() {
                return Err(LexError::MalformedEscape);
            }
            self.escaped = true;
            return Ok(None);
        }
        if ch == b'\'' && !self.in_double {
            self.in_single = !self.in_single;
            return Ok(None);
        }
        if ch == b'"' && !self.in_single {
            self.in_double = !self.in_double;
            return Ok(None);
        }
        if self.in_single || self.in_double {
            return Ok(None);
        }
        Ok(Some(ch))
    }

    const fn finish(self) -> Result<(), LexError> {
        if self.escaped {
            return Err(LexError::MalformedEscape);
        }
        if self.in_single || self.in_double {
            return Err(LexError::UnbalancedQuote);
        }
        Ok(())
    }
}

/// Splits a command line on its unquoted pipes.
///
/// `||` is a control operator, not a pipe, and `>|` is a redirection, so
/// neither starts a new segment.
pub fn pipe_segments(command: &str) -> Result<Vec<PipeSegment<'_>>, LexError> {
    check_input(command)?;

    let bytes = command.as_bytes();
    let mut segments = Vec::new();
    let mut scan = ShellScan::default();
    let mut segment_start = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        if let Some(ch) = scan.unquoted(bytes, index)?
            && ch == b'|'
        {
            if index > 0 && bytes[index - 1] == b'>' {
                index += 1;
                continue;
            }
            if index + 1 < bytes.len() && bytes[index + 1] == b'|' {
                index += 2;
                continue;
            }
            segments.push(trim_segment(command, segment_start, index));
            segment_start = index + 1;
        }
        index += 1;
    }

    scan.finish()?;
    segments.push(trim_segment(command, segment_start, bytes.len()));
    Ok(segments)
}

fn trim_segment(command: &str, raw_start: usize, raw_end: usize) -> PipeSegment<'_> {
    let bytes = command.as_bytes();
    let mut start = raw_start;
    let mut end = raw_end;
    while start < end && is_whitespace(bytes[start]) {
        start += 1;
    }
    while end > start && is_whitespace(bytes[end - 1]) {
        end -= 1;
    }
    PipeSegment {
        text: &command[start..end],
        start,
        end,
    }
}

/// Conservative shell-shape detector for syntax that needs a real shell parser.
///
/// It recognizes common unquoted compound/subshell ASCII metacharacters only;
/// it intentionally does not model every POSIX shell grammar production.
#[must_use]
pub fn unsafe_compound_indicator(command: &str) -> bool {
    if check_input(command).is_err() {
        return true;
    }

    let bytes = command.as_bytes();
    let mut scan = ShellScan::default();
    for index in 0..bytes.len() {
        let Ok(maybe_ch) = scan.unquoted(bytes, index) else {
            return true;
        };
        let Some(ch) = maybe_ch else { continue };

        if ch == b'$' && index + 1 < bytes.len() && bytes[index + 1] == b'(' {
            return true;
        }
        if ch == b'`' {
            return true;
        }
        if matches!(ch, b'(' | b')' | b'{' | b'}') {
            return true;
        }
        if ch == b';' || ch == b'\n' {
            return true;
        }
        if ch == b'&' {
            if index + 1 < bytes.len() && bytes[index + 1] == b'>' {
                continue;
            }
            if index > 0 && bytes[index - 1] == b'>' {
                continue;
            }
            return true;
        }
        if ch == b'|' && index + 1 < bytes.len() && bytes[index + 1] == b'|' {
            return true;
        }
    }
    scan.finish().is_err()
}

/// Splits one command into argv words and the shell operators between them.
///
/// An empty command lexes to an empty token list, which is a different answer
/// from refusing to lex it at all.
pub fn tokenize_argv(command: &str) -> Result<Vec<ArgvToken<'_>>, LexError> {
    check_input(command)?;

    let bytes = command.as_bytes();
    let mut tokens = Vec::new();
    let mut value: Vec<u8> = Vec::new();

    let mut token_start = 0usize;
    let mut token_active = false;
    let mut token_quoted = false;
    let mut in_single = false;
    let mut in_double = false;

    let mut index = 0usize;
    while index < bytes.len() {
        let ch = bytes[index];

        if !in_single && !in_double {
            if is_whitespace(ch) {
                if token_active {
                    finish_token(&mut tokens, &mut value, command, token_start, index, token_quoted);
                }
                token_active = false;
                token_quoted = false;
                index += 1;
                continue;
            }

            if let Some(op_len) = redirection_operator_len(bytes, index) {
                if token_active {
                    finish_token(&mut tokens, &mut value, command, token_start, index, token_quoted);
                }
                append_operator_token(&mut tokens, command, index, index + op_len);
                token_active = false;
                token_quoted = false;
                index += op_len;
                continue;
            }

            if let Some(op_len) = control_operator_len(bytes, index) {
                if token_active {
                    finish_token(&mut tokens, &mut value, command, token_start, index, token_quoted);
                }
                append_operator_token(&mut tokens, command, index, index + op_len);
                token_active = false;
                token_quoted = false;
                index += op_len;
                continue;
            }
        }

        if ch == b'\\' && !in_single && bytes.get(index + 1) == Some(&b'\n') {
            index += 2;
            continue;
        }

        if !token_active {
            token_start = index;
            token_active = true;
        }

        if ch == b'\'' && !in_double {
            in_single = !in_single;
            token_quoted = true;
            index += 1;
            continue;
        }
        if ch == b'"' && !in_single {
            in_double = !in_double;
            token_quoted = true;
            index += 1;
            continue;
        }
        if ch == b'\\' && !in_single {
            if index + 1 >= bytes.len() {
                return Err(LexError::MalformedEscape);
            }
            if in_double && !matches!(bytes[index + 1], b'$' | b'`' | b'"' | b'\\') {
                value.push(ch);
            }
            value.push(bytes[index + 1]);
            index += 2;
            continue;
        }

        value.push(ch);
        index += 1;
    }

    if in_single || in_double {
        return Err(LexError::UnbalancedQuote);
    }
    if token_active {
        finish_token(&mut tokens, &mut value, command, token_start, bytes.len(), token_quoted);
    }
    Ok(tokens)
}

fn finish_token<'command>(
    tokens: &mut Vec<ArgvToken<'command>>,
    value: &mut Vec<u8>,
    command: &'command str,
    start: usize,
    end: usize,
    quoted: bool,
) {
    tokens.push(ArgvToken {
        raw: &command[start..end],
        value: String::from_utf8(std::mem::take(value)).expect(VALUE_IS_UTF8),
        start,
        end,
        quoted,
    });
}

fn append_operator_token<'command>(
    tokens: &mut Vec<ArgvToken<'command>>,
    command: &'command str,
    start: usize,
    end: usize,
) {
    let raw = &command[start..end];
    tokens.push(ArgvToken {
        raw,
        value: raw.to_owned(),
        start,
        end,
        quoted: false,
    });
}

fn redirection_operator_len(input: &[u8], start: usize) -> Option<usize> {
    let ch = input[start];
    if ch == b'&' && start + 1 < input.len() && input[start + 1] == b'>' {
        if start + 2 < input.len() && input[start + 2] == b'>' {
            return Some(3);
        }
        return Some(2);
    }
    if ch == b'<' {
        if start + 2 < input.len() && input[start + 1] == b'<' && input[start + 2] == b'<' {
            return Some(3);
        }
        if start + 1 < input.len() && matches!(input[start + 1], b'<' | b'&' | b'>') {
            return Some(2);
        }
        return Some(1);
    }
    if ch == b'>' {
        if start + 1 < input.len() && matches!(input[start + 1], b'>' | b'|' | b'&') {
            return Some(2);
        }
        return Some(1);
    }
    None
}

/// Classifies a redirection operator, or returns `None` when the token is not
/// a redirection at all.
#[must_use]
pub fn redirection_kind(value: &str) -> Option<RedirectionKind> {
    match value {
        "<" => Some(RedirectionKind::ReadPath),
        "<>" => Some(RedirectionKind::ReadWritePath),
        "<<" | "<<<" | "<&" => Some(RedirectionKind::Unsupported),
        ">" | ">>" | ">|" | "&>" | "&>>" | ">&" => Some(RedirectionKind::WritePath),
        _ => None,
    }
}

fn control_operator_len(input: &[u8], start: usize) -> Option<usize> {
    match input[start] {
        b';' | b'(' | b')' | b'{' | b'}' => Some(1),
        b'|' => Some(if start + 1 < input.len() && input[start + 1] == b'|' {
            2
        } else {
            1
        }),
        b'&' => Some(if start + 1 < input.len() && input[start + 1] == b'&' {
            2
        } else {
            1
        }),
        _ => None,
    }
}

/// Peels safe environment assignments and process wrappers off the front of an
/// argv, leaving the program that will actually run.
///
/// Returns `None` when a wrapper is present but its own arguments cannot be
/// accounted for, because guessing there would name the wrong program.
#[must_use]
pub fn wrapper_strip_argv<'tokens, 'command>(
    argv: &'tokens [ArgvToken<'command>],
) -> Option<&'tokens [ArgvToken<'command>]> {
    let mut rest = argv;
    while let Some(head) = rest.first() {
        if is_safe_env_assignment(&head.value) {
            rest = &rest[1..];
            continue;
        }

        rest = match head.value.as_str() {
            "env" => strip_env(rest)?,
            "nice" => strip_nice(rest)?,
            "stdbuf" => strip_stdbuf(rest)?,
            "unbuffer" | "nohup" => {
                if rest.len() < 2 {
                    return None;
                }
                &rest[1..]
            }
            "time" => strip_time(rest)?,
            "timeout" => strip_timeout(rest)?,
            _ => return Some(rest),
        };
    }
    Some(rest)
}

fn strip_env<'tokens, 'command>(argv: &'tokens [ArgvToken<'command>]) -> Option<&'tokens [ArgvToken<'command>]> {
    let mut index = 1usize;
    let mut saw_assignment = false;
    while index < argv.len() && is_safe_env_assignment(&argv[index].value) {
        saw_assignment = true;
        index += 1;
    }
    if !saw_assignment || index >= argv.len() {
        return None;
    }
    Some(&argv[index..])
}

fn strip_nice<'tokens, 'command>(argv: &'tokens [ArgvToken<'command>]) -> Option<&'tokens [ArgvToken<'command>]> {
    let mut index = 1usize;
    if let Some(token) = argv.get(index) {
        let arg = token.value.as_str();
        if arg == "-n" || arg == "--adjustment" {
            if index + 1 >= argv.len() || !is_signed_integer(&argv[index + 1].value) {
                return None;
            }
            index += 2;
        } else if let Some(adjustment) = arg.strip_prefix("--adjustment=") {
            if !is_signed_integer(adjustment) {
                return None;
            }
            index += 1;
        } else if arg.len() > 1 && arg.starts_with('-') && is_signed_integer(&arg[1..]) {
            index += 1;
        }
    }
    if index >= argv.len() {
        return None;
    }
    Some(&argv[index..])
}

fn strip_stdbuf<'tokens, 'command>(argv: &'tokens [ArgvToken<'command>]) -> Option<&'tokens [ArgvToken<'command>]> {
    let mut index = 1usize;
    let mut saw_option = false;
    while index < argv.len() {
        let arg = argv[index].value.as_str();
        if !arg.starts_with('-') {
            break;
        }
        saw_option = true;
        if matches!(arg, "-i" | "-o" | "-e" | "--input" | "--output" | "--error") {
            if index + 1 >= argv.len() || has_shell_metachar(argv[index + 1].raw) {
                return None;
            }
            index += 2;
            continue;
        }
        if arg.starts_with("-i")
            || arg.starts_with("-o")
            || arg.starts_with("-e")
            || arg.starts_with("--input=")
            || arg.starts_with("--output=")
            || arg.starts_with("--error=")
        {
            if has_shell_metachar(argv[index].raw) {
                return None;
            }
            index += 1;
            continue;
        }
        return None;
    }
    if !saw_option || index >= argv.len() {
        return None;
    }
    Some(&argv[index..])
}

fn strip_time<'tokens, 'command>(argv: &'tokens [ArgvToken<'command>]) -> Option<&'tokens [ArgvToken<'command>]> {
    let mut index = 1usize;
    while index < argv.len() && argv[index].value == "-p" {
        index += 1;
    }
    if index >= argv.len() {
        return None;
    }
    Some(&argv[index..])
}

fn strip_timeout<'tokens, 'command>(argv: &'tokens [ArgvToken<'command>]) -> Option<&'tokens [ArgvToken<'command>]> {
    let mut index = 1usize;
    while index < argv.len() {
        let arg = argv[index].value.as_str();
        if !arg.starts_with('-') || arg == "-" {
            break;
        }

        if matches!(arg, "--foreground" | "--preserve-status" | "--verbose" | "-v") {
            index += 1;
            continue;
        }
        if arg == "-k" || arg == "--kill-after" {
            if index + 1 >= argv.len()
                || !is_duration(&argv[index + 1].value)
                || has_shell_metachar(argv[index + 1].raw)
            {
                return None;
            }
            index += 2;
            continue;
        }
        if arg == "-s" || arg == "--signal" {
            if index + 1 >= argv.len() || !is_signal(&argv[index + 1].value) || has_shell_metachar(argv[index + 1].raw)
            {
                return None;
            }
            index += 2;
            continue;
        }
        if let Some(duration) = arg.strip_prefix("--kill-after=") {
            if !is_duration(duration) || has_shell_metachar(argv[index].raw) {
                return None;
            }
            index += 1;
            continue;
        }
        if let Some(signal) = arg.strip_prefix("--signal=") {
            if !is_signal(signal) || has_shell_metachar(argv[index].raw) {
                return None;
            }
            index += 1;
            continue;
        }
        return None;
    }

    if index >= argv.len() || !is_duration(&argv[index].value) || has_shell_metachar(argv[index].raw) {
        return None;
    }
    index += 1;
    if index >= argv.len() {
        return None;
    }
    Some(&argv[index..])
}

/// Whether a token is a `NAME=value` assignment for a variable that changing
/// cannot change what the command does.
#[must_use]
pub fn is_safe_env_assignment(token: &str) -> bool {
    let Some(eq) = token.find('=') else {
        return false;
    };
    if eq == 0 {
        return false;
    }
    is_safe_env_name(&token[..eq])
}

fn is_safe_env_name(name: &str) -> bool {
    matches!(
        name,
        "CI" | "NODE_ENV"
            | "BUN_ENV"
            | "DENO_ENV"
            | "PYTHONUNBUFFERED"
            | "PYTHONWARNINGS"
            | "RUST_LOG"
            | "RUST_BACKTRACE"
            | "TERM"
            | "COLORTERM"
            | "NO_COLOR"
            | "FORCE_COLOR"
            | "CLICOLOR"
            | "CLICOLOR_FORCE"
            | "LANG"
            | "LC_ALL"
            | "LC_CTYPE"
            | "LC_MESSAGES"
            | "TZ"
            | "CC"
            | "CXX"
            | "AR"
            | "AS"
            | "LD"
            | "CFLAGS"
            | "CXXFLAGS"
            | "CPPFLAGS"
            | "LDFLAGS"
            | "MAKEFLAGS"
            | "CMAKE_BUILD_TYPE"
    )
}

fn check_input(input: &str) -> Result<(), LexError> {
    if input.as_bytes().contains(&0) {
        return Err(LexError::EmbeddedNul);
    }
    Ok(())
}

fn is_whitespace(ch: u8) -> bool {
    WHITESPACE.contains(&ch)
}

fn is_signed_integer(value: &str) -> bool {
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    !digits.is_empty() && digits.bytes().all(|ch| ch.is_ascii_digit())
}

fn is_duration(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut saw_digit = false;
    let mut saw_dot = false;
    for (index, ch) in bytes.iter().copied().enumerate() {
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

fn is_signal(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|ch| ch.is_ascii_alphanumeric())
}

fn has_shell_metachar(value: &str) -> bool {
    value.bytes().any(|ch| {
        matches!(
            ch,
            b';' | b'&' | b'|' | b'(' | b')' | b'{' | b'}' | b'<' | b'>' | b'$' | b'`' | b'\'' | b'"'
        )
    })
}

#[cfg(test)]
mod tests;
