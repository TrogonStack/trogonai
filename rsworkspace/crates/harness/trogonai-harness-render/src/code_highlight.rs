//! Byte-preserving syntax highlighting for registered language profiles.

use trogonai_harness_text::theme::{self, SyntaxPalette, Theme as SharedTheme};

use crate::code_highlight_languages::{BlockComment, KeywordCase, NumberColoring, Profile};

/// Syntax color themes supported by the renderer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Theme {
    /// Palette intended for dark terminal backgrounds.
    Dark,
    /// Palette intended for light terminal backgrounds.
    Light,
}

fn palette_for_theme(theme: Theme) -> SyntaxPalette {
    let active = theme::current();
    if active.light == (theme == Theme::Light) {
        return active.syntax.clone();
    }
    if theme == Theme::Light {
        SharedTheme::trogonai_light().syntax.clone()
    } else {
        SharedTheme::trogonai_dark().syntax.clone()
    }
}

/// Applies profile syntax colors while preserving every source byte.
pub fn highlight(source: &[u8], profile: &Profile, theme: Theme) -> Vec<u8> {
    highlight_with_base(source, profile, theme, None)
}

/// Applies syntax colors and restores `base_style` after each colored token.
pub fn highlight_with_base(source: &[u8], profile: &Profile, theme: Theme, base_style: Option<&[u8]>) -> Vec<u8> {
    let mut styled = Vec::new();
    let palette = palette_for_theme(theme);
    if let Some(base) = base_style {
        styled.extend_from_slice(base);
    }
    if !palette.enabled {
        styled.extend_from_slice(source);
        return styled;
    }
    let shell = profile.label == "sh";
    let operators: &[u8] = if shell { SHELL_OPERATORS } else { b"" };
    let mut index = 0;
    let mut command_position = shell;
    while index < source.len() {
        let byte = source[index];
        if byte == b'\n' {
            styled.push(b'\n');
            command_position = shell;
            index += 1;
            continue;
        }
        if let Some(end) = block_comment_end(source, index, profile.block_comment) {
            append_styled(&mut styled, &palette.comment_style, &source[index..end], base_style);
            command_position = false;
            index = end;
            continue;
        }
        if let Some(end) = line_comment_end(source, index, profile.line_comments) {
            append_styled(&mut styled, &palette.comment_style, &source[index..end], base_style);
            command_position = false;
            index = end;
            continue;
        }
        if is_quote(byte, profile.quotes) {
            let end = quoted_end(source, index);
            if profile.dollar_vars && byte == b'"' {
                append_double_quoted(&mut styled, &palette, &source[index..end], base_style);
            } else {
                append_styled(&mut styled, &palette.string_style, &source[index..end], base_style);
            }
            command_position = false;
            index = end;
            continue;
        }
        if is_number_start(source, index) {
            let end = number_end(source, index);
            let colored = match profile.numbers {
                NumberColoring::All => true,
                NumberColoring::RedirectDescriptorsOnly => is_redirect_descriptor(source, index, end),
                NumberColoring::Plain => false,
            };
            if colored {
                append_styled(&mut styled, &palette.number_style, &source[index..end], base_style);
            } else {
                styled.extend_from_slice(&source[index..end]);
            }
            command_position = false;
            index = end;
            continue;
        }
        if profile.dollar_vars && byte == b'$' {
            if source.get(index + 1) == Some(&b'(') {
                append_styled(&mut styled, &palette.operator_style, b"$(", base_style);
                command_position = true;
                index += 2;
                continue;
            }
            if let Some(end) = dollar_var_end(source, index, source.len()) {
                append_styled(&mut styled, &palette.variable_style, &source[index..end], base_style);
                command_position = false;
                index = end;
                continue;
            }
        }
        if profile.dollar_vars && byte == b'~' && is_tilde_start(source, index, operators) {
            append_styled(&mut styled, &palette.variable_style, b"~", base_style);
            command_position = false;
            index += 1;
            continue;
        }
        if shell
            && byte == b'-'
            && let Some(end) = shell_flag_end(source, index)
        {
            append_styled(&mut styled, &palette.number_style, &source[index..end], base_style);
            command_position = false;
            index = end;
            continue;
        }
        if shell && SHELL_OPERATORS.contains(&byte) {
            let mut end = index + 1;
            while end < source.len() && SHELL_OPERATORS.contains(&source[end]) {
                end += 1;
            }
            let run = &source[index..end];
            append_styled(&mut styled, &palette.operator_style, run, base_style);
            command_position = !run.iter().any(|byte| matches!(byte, b'<' | b'>'));
            index = end;
            continue;
        }
        if shell && byte == b'`' {
            styled.push(byte);
            command_position = true;
            index += 1;
            continue;
        }
        if is_identifier_start(byte) {
            let end = identifier_end(source, index);
            let token = &source[index..end];
            let after_path_separator = index > 0 && source[index - 1] == b'/';
            let colored = if shell {
                let command_word = command_position && !after_path_separator;
                let control = SHELL_COMMAND_PREFIXES.contains(&token);
                if command_word {
                    let style = if control {
                        &palette.keyword_style
                    } else {
                        &palette.function_style
                    };
                    append_styled(&mut styled, style, token, base_style);
                }
                command_position = command_word && control;
                command_word
            } else if !after_path_separator && in_list(token, profile.keywords, profile.keyword_case) {
                append_styled(&mut styled, &palette.keyword_style, token, base_style);
                true
            } else if !after_path_separator && in_list(token, profile.literals, profile.keyword_case) {
                append_styled(&mut styled, &palette.number_style, token, base_style);
                true
            } else {
                false
            };
            if !colored {
                styled.extend_from_slice(token);
            }
            index = end;
            continue;
        }
        styled.push(byte);
        if !byte.is_ascii_whitespace() {
            command_position = false;
        }
        index += 1;
    }
    styled
}

/// Added and removed line colors a diff is painted with, resolved by the caller
/// for the terminal's color capability.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DiffMarkers<'a> {
    /// Opens an added line.
    pub added: &'a [u8],
    /// Opens a removed line.
    pub removed: &'a [u8],
}

/// Paints a patch line by line: `+`/`-` lines in the caller's marker colors, `@@`
/// hunks in the keyword color, and file metadata in the comment color. Every source
/// byte is kept, and a theme with syntax disabled gets the source back unchanged.
#[must_use]
pub fn highlight_diff(source: &[u8], theme: Theme, markers: DiffMarkers<'_>) -> Vec<u8> {
    let palette = palette_for_theme(theme);
    if !palette.enabled {
        return source.to_vec();
    }
    let mut styled = Vec::with_capacity(source.len());
    for (index, line) in source.split(|byte| *byte == b'\n').enumerate() {
        if index > 0 {
            styled.push(b'\n');
        }
        let style: Option<&[u8]> = if line.starts_with(b"+++") || line.starts_with(b"---") {
            Some(palette.comment_style.as_bytes())
        } else if line.starts_with(b"+") {
            Some(markers.added)
        } else if line.starts_with(b"-") {
            Some(markers.removed)
        } else if line.starts_with(b"@@") {
            Some(palette.keyword_style.as_bytes())
        } else if DIFF_METADATA_PREFIXES.iter().any(|prefix| line.starts_with(prefix)) {
            Some(palette.comment_style.as_bytes())
        } else {
            None
        };
        match style {
            Some(open) => {
                styled.extend_from_slice(open);
                styled.extend_from_slice(line);
                styled.extend_from_slice(
                    std::str::from_utf8(open)
                        .map_or("\x1b[0m", theme::closing_for)
                        .as_bytes(),
                );
            }
            None => styled.extend_from_slice(line),
        }
    }
    styled
}

mod constants;
use constants::{DIFF_METADATA_PREFIXES, SHELL_COMMAND_PREFIXES, SHELL_OPERATORS};

/// The 2 in `2>` and the 1 in `>&1` keep the number color while bare number
/// arguments stay plain.
fn is_redirect_descriptor(source: &[u8], start: usize, end: usize) -> bool {
    let is_redirect = |byte: u8| matches!(byte, b'>' | b'<');
    source.get(end).copied().is_some_and(is_redirect)
        || (start > 0 && is_redirect(source[start - 1]))
        || (start > 1 && source[start - 1] == b'&' && is_redirect(source[start - 2]))
}

fn is_tilde_start(source: &[u8], index: usize, operators: &[u8]) -> bool {
    if index > 0 {
        let previous = source[index - 1];
        if !previous.is_ascii_whitespace() && !operators.contains(&previous) && previous != b'(' && previous != b'`' {
            return false;
        }
    }
    source
        .get(index + 1)
        .is_some_and(|next| *next == b'/' || is_identifier_start(*next) || next.is_ascii_digit())
}

/// Double-quoted shell spans interpolate: `$name`, `${name}` and `$(` take the
/// keyword color while the rest keeps the string color.
fn append_double_quoted(output: &mut Vec<u8>, palette: &SyntaxPalette, text: &[u8], base_style: Option<&[u8]>) {
    let inner_end = if text.len() > 1 && text.ends_with(b"\"") {
        text.len() - 1
    } else {
        text.len()
    };
    let mut chunk_start = 0;
    let mut index = 1;
    while index < inner_end {
        if text[index] == b'$' && text[index - 1] != b'\\' {
            let variable_end = if text.get(index + 1) == Some(&b'(') && index + 1 < inner_end {
                Some(index + 2)
            } else {
                dollar_var_end(text, index, inner_end)
            };
            if let Some(end) = variable_end {
                if chunk_start < index {
                    append_styled(output, &palette.string_style, &text[chunk_start..index], base_style);
                }
                append_styled(output, &palette.variable_style, &text[index..end], base_style);
                chunk_start = end;
                index = end;
                continue;
            }
        }
        index += 1;
    }
    if chunk_start < text.len() {
        append_styled(output, &palette.string_style, &text[chunk_start..], base_style);
    }
}

fn append_styled(output: &mut Vec<u8>, style: impl AsRef<str>, text: &[u8], base_style: Option<&[u8]>) {
    let style = style.as_ref();
    output.extend_from_slice(style.as_bytes());
    output.extend_from_slice(text);
    output.extend_from_slice(theme::closing_for(style).as_bytes());
    if let Some(base) = base_style {
        output.extend_from_slice(base);
    }
}

fn block_comment_end(source: &[u8], index: usize, block_comment: Option<BlockComment>) -> Option<usize> {
    let comment = block_comment?;
    if !source[index..].starts_with(comment.start) {
        return None;
    }
    let content_start = index + comment.start.len();
    let close_start = source[content_start..]
        .windows(comment.end.len())
        .position(|window| window == comment.end)
        .map_or(source.len(), |relative| content_start + relative);
    Some(close_start + comment.end.len().min(source.len() - close_start))
}

fn line_comment_end(source: &[u8], index: usize, prefixes: &[&[u8]]) -> Option<usize> {
    prefixes
        .iter()
        .any(|prefix| source[index..].starts_with(prefix))
        .then(|| line_end(source, index))
}

fn line_end(source: &[u8], start: usize) -> usize {
    source[start..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(source.len(), |relative| start + relative)
}

fn is_quote(byte: u8, quotes: &[u8]) -> bool {
    quotes.contains(&byte)
}

fn quoted_end(source: &[u8], start: usize) -> usize {
    let quote = source[start];
    let mut index = start + 1;
    while index < source.len() {
        if source[index] == b'\n' {
            return index;
        }
        if source[index] == b'\\' && index + 1 < source.len() {
            index += 2;
            continue;
        }
        if source[index] == quote {
            return index + 1;
        }
        index += 1;
    }
    source.len()
}

fn is_number_start(source: &[u8], index: usize) -> bool {
    if !source[index].is_ascii_digit() || (index > 0 && is_identifier_continue(source[index - 1])) {
        return false;
    }
    !(index >= 2 && source[index - 1] == b'-' && is_identifier_continue(source[index - 2]))
}

fn number_end(source: &[u8], start: usize) -> usize {
    let mut index = start;
    while index < source.len()
        && (source[index].is_ascii_alphanumeric() || source[index] == b'.' || source[index] == b'_')
    {
        index += 1;
    }
    index
}

fn is_identifier_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$'
}

fn is_identifier_continue(byte: u8) -> bool {
    is_identifier_start(byte) || byte.is_ascii_digit()
}

fn identifier_end(source: &[u8], start: usize) -> usize {
    let mut index = start + 1;
    while index < source.len() && is_identifier_continue(source[index]) {
        index += 1;
    }
    index
}

fn dollar_var_end(source: &[u8], start: usize, limit: usize) -> Option<usize> {
    let next = start + 1;
    if next >= limit {
        return None;
    }
    let byte = source[next];
    if byte == b'{' {
        let close = next + 1 + source[next + 1..].iter().position(|candidate| *candidate == b'}')?;
        return (close < limit).then_some(close + 1);
    }
    if byte.is_ascii_alphabetic() || byte == b'_' {
        let mut end = next + 1;
        while end < limit && is_identifier_continue(source[end]) {
            end += 1;
        }
        Some(end)
    } else if byte.is_ascii_digit() || b"?#@*!$".contains(&byte) {
        Some(next + 1)
    } else {
        None
    }
}

fn shell_flag_end(source: &[u8], start: usize) -> Option<usize> {
    if start > 0 {
        let previous = source[start - 1];
        if !previous.is_ascii_whitespace() && !SHELL_OPERATORS.contains(&previous) {
            return None;
        }
    }
    let next = start + 1;
    let byte = *source.get(next)?;
    if !byte.is_ascii_alphanumeric() && byte != b'-' {
        return None;
    }
    let mut end = next;
    while end < source.len() && (source[end].is_ascii_alphanumeric() || source[end] == b'-') {
        end += 1;
    }
    Some(end)
}

fn in_list(token: &[u8], options: &[&[u8]], keyword_case: KeywordCase) -> bool {
    options.iter().any(|option| match keyword_case {
        KeywordCase::Sensitive => token == *option,
        KeywordCase::AsciiInsensitive => token.eq_ignore_ascii_case(option),
    })
}

#[cfg(test)]
fn ansi_sequence_end(text: &[u8], start: usize) -> usize {
    if start.checked_add(2).is_none_or(|end| end > text.len()) || text[start] != 0x1b || text[start + 1] != b'[' {
        return start;
    }
    let mut index = start + 2;
    while index < text.len() {
        if (b'@'..=b'~').contains(&text[index]) {
            return index + 1;
        }
        index += 1;
    }
    start
}

#[cfg(test)]
fn strip_ansi(text: &[u8]) -> Vec<u8> {
    let mut plain = Vec::new();
    let mut index = 0;
    while index < text.len() {
        if text[index] == 0x1b {
            let end = ansi_sequence_end(text, index);
            if end > index {
                index = end;
                continue;
            }
        }
        plain.push(text[index]);
        index += 1;
    }
    plain
}

#[cfg(test)]
fn count(text: &[u8], needle: &[u8]) -> usize {
    let mut result = 0;
    let mut start = 0;
    while let Some(relative) = text[start..].windows(needle.len()).position(|window| window == needle) {
        result += 1;
        start += relative + needle.len();
    }
    result
}

#[cfg(test)]
mod tests;
