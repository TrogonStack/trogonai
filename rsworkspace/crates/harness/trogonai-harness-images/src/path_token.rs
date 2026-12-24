//! Recognizing an image path somebody typed, without touching the filesystem.
//!
//! A person pastes a path into the composer the way their file manager handed
//! it to them: escaped spaces, wrapping quotes, a leading `@`, a comma or a
//! question mark run onto the end of the sentence. Deciding whether that text
//! even looks like an image has to happen before anything opens a file, so
//! every answer here comes from the bytes alone.
//!
//! The suffix is kept separate from the path rather than trimmed away, because
//! whoever rewrites the text has to put the punctuation back.

/// A shell token split into the path it names and the sentence punctuation
/// that trailed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImagePathToken<'a> {
    /// The path, still carrying its quotes and escapes.
    pub path: &'a str,
    /// Sentence punctuation that followed the path, possibly empty.
    pub suffix: &'a str,
}

/// Reads a path the way a shell would: outer quotes dropped, backslash
/// escapes resolved to the byte that followed them.
#[must_use]
pub fn normalize_path_input(input: &str) -> String {
    let trimmed = input.trim_matches(|scalar| matches!(scalar, ' ' | '\t' | '\r' | '\n'));
    let slice = strip_balanced_outer_quotes(trimmed);

    let mut out = String::with_capacity(slice.len());
    let mut scalars = slice.chars();
    while let Some(scalar) = scalars.next() {
        if scalar == '\\'
            && let Some(escaped) = scalars.next()
        {
            out.push(escaped);
            continue;
        }
        out.push(scalar);
    }
    out
}

pub use crate::image_data::detect_media_type_from_bytes;

mod constants;
use constants::IMAGE_EXTENSIONS;

/// Splits a single shell token into the image path it names and the
/// punctuation that trailed it.
///
/// Answers `None` when the token does not name an image: a doubled `@`, an
/// extension nothing here can open, or punctuation that belongs to the path
/// rather than to the sentence.
#[must_use]
pub fn split_image_path_token(raw: &str) -> Option<ImagePathToken<'_>> {
    let trimmed = raw.trim_matches(|scalar| matches!(scalar, ' ' | '\t' | '\r' | '\n'));
    let path_start = usize::from(trimmed.starts_with('@'));
    if path_start == 1 && trimmed[path_start..].starts_with('@') {
        return None;
    }
    let suffix_start = trailing_sentence_punctuation_start(trimmed);
    if path_start >= suffix_start {
        return None;
    }
    let path = trimmed.get(path_start..suffix_start)?;
    let extension = extension_ignoring_escapes(strip_balanced_outer_quotes(path));
    if !IMAGE_EXTENSIONS
        .iter()
        .any(|candidate| extension.eq_ignore_ascii_case(candidate))
    {
        return None;
    }
    Some(ImagePathToken {
        path,
        suffix: trimmed.get(suffix_start..)?,
    })
}

/// Reports whether a single shell token names an image.
#[must_use]
pub fn looks_like_image_path_token(raw: &str) -> bool {
    split_image_path_token(raw).is_some()
}

/// Reports whether any shell token in `text` names an image.
///
/// Nothing is opened and nothing is resolved: this is the cheap question a
/// composer asks on every keystroke.
#[must_use]
pub fn has_image_path_token(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut at = 0usize;
    while at < bytes.len() {
        while at < bytes.len() && is_whitespace(bytes[at]) {
            at += 1;
        }
        if at >= bytes.len() {
            break;
        }
        let start = at;
        at = next_shell_token_end(text, start);
        if text.get(start..at).is_some_and(looks_like_image_path_token) {
            return true;
        }
    }
    false
}

/// Finds where the shell token starting at `start` ends.
///
/// Quotes and backslashes hold a token together across the spaces inside them,
/// which is the whole reason a path with a space in it survives being typed.
#[must_use]
pub fn next_shell_token_end(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let mut at = start;
    let mut quote: Option<u8> = None;
    while at < bytes.len() {
        let byte = bytes[at];
        if let Some(active) = quote {
            if byte == b'\\' && at + 1 < bytes.len() {
                at += 2;
                continue;
            }
            if byte == active {
                quote = None;
            }
            at += 1;
            continue;
        }
        if byte == b'\\' && at + 1 < bytes.len() {
            at += 2;
            continue;
        }
        if byte == b'"' || byte == b'\'' {
            quote = Some(byte);
            at += 1;
            continue;
        }
        if is_whitespace(byte) {
            break;
        }
        at += 1;
    }
    at
}

/// Reports whether a byte separates shell tokens.
#[must_use]
pub fn is_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

/// Finds where the trailing run of sentence punctuation begins.
///
/// Punctuation only counts as the sentence's when it is outside quotes and not
/// escaped, so `photo.png,` gives its comma back to the sentence while
/// `"photo.png,"` keeps it.
fn trailing_sentence_punctuation_start(bytes: &str) -> usize {
    let bytes = bytes.as_bytes();
    let mut suffix_start = bytes.len();
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    for (index, &byte) in bytes.iter().enumerate() {
        if escaped {
            suffix_start = index + 1;
            escaped = false;
            continue;
        }
        if byte == b'\\' {
            suffix_start = index + 1;
            escaped = true;
            continue;
        }
        if let Some(active) = quote {
            suffix_start = index + 1;
            if byte == active {
                quote = None;
            }
            continue;
        }
        if byte == b'"' || byte == b'\'' {
            suffix_start = index + 1;
            quote = Some(byte);
            continue;
        }
        if !is_sentence_punctuation(byte) {
            suffix_start = index + 1;
        }
    }
    suffix_start
}

/// Reports whether a byte is punctuation a sentence would end with.
fn is_sentence_punctuation(byte: u8) -> bool {
    matches!(byte, b',' | b'.' | b';' | b':' | b'!' | b'?')
}

/// Drops one pair of matching quotes wrapping the whole slice.
fn strip_balanced_outer_quotes(bytes: &str) -> &str {
    let raw = bytes.as_bytes();
    if raw.len() < 2 {
        return bytes;
    }
    let first = raw[0];
    let last = raw[raw.len() - 1];
    if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
        return &bytes[1..bytes.len() - 1];
    }
    bytes
}

/// Returns the extension, counting only a dot the shell would not have eaten.
fn extension_ignoring_escapes(raw: &str) -> &str {
    let bytes = raw.as_bytes();
    let mut dot_index: Option<usize> = None;
    let mut at = 0usize;
    while at < bytes.len() {
        if bytes[at] == b'\\' && at + 1 < bytes.len() {
            at += 2;
            continue;
        }
        if bytes[at] == b'.' {
            dot_index = Some(at);
        }
        at += 1;
    }
    dot_index.map_or("", |index| &raw[index..])
}

#[cfg(test)]
mod tests;
