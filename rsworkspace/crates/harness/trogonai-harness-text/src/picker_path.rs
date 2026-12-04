//! A path as a file picker can write it back into a prompt line.

use crate::is_terminal_safe;

/// A path that the picker's grammar can express.
///
/// Holding one of these is that answer, so a path reaches the picker's output only by having
/// been checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PickerPath<'p>(&'p str);

impl<'p> PickerPath<'p> {
    /// A path the picker may offer, or nothing if it cannot be written.
    #[must_use]
    pub fn new(path: &'p str) -> Option<Self> {
        is_representable(path).then_some(Self(path))
    }

    /// The path itself.
    #[must_use]
    pub const fn as_str(self) -> &'p str {
        self.0
    }

    /// Whether inserting this path means quoting it.
    #[must_use]
    pub fn needs_quotes(self) -> bool {
        path_needs_quotes(self.0)
    }
}

impl core::fmt::Display for PickerPath<'_> {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(self.0)
    }
}

/// Whether a path may be written into a prompt line at all.
#[must_use]
pub fn is_representable(path: &str) -> bool {
    !path.is_empty() && is_terminal_safe(path.as_bytes())
}

/// Whether a path has to be quoted to survive being inserted into a prompt line.
#[must_use]
pub fn path_needs_quotes(path: &str) -> bool {
    if path.ends_with('.') {
        return true;
    }
    for byte in path.bytes() {
        if byte >= 0x80 || byte.is_ascii_alphanumeric() {
            continue;
        }
        if !matches!(byte, b'_' | b'-' | b'.' | b'/' | b'~') {
            return true;
        }
    }
    false
}

fn is_separator(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

fn is_start_boundary(byte: u8) -> bool {
    is_separator(byte) || matches!(byte, b'(' | b'[' | b'{' | b'<' | b'\'' | b'"' | b'`')
}

fn is_sentence_punctuation(byte: u8) -> bool {
    matches!(byte, b',' | b'.' | b';' | b':' | b'!' | b'?')
}

/// Where a legacy image token ends, not shell expansion or path decoding.
#[must_use]
pub fn token_end(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let mut index = start;
    let mut quote = None;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'\\' && index + 1 < bytes.len() {
            index += 1;
        } else if let Some(active) = quote {
            if byte == active {
                quote = None;
            }
        } else if byte == b'"' || byte == b'\'' {
            quote = Some(byte);
        } else if is_separator(byte) {
            break;
        }
        index += 1;
    }
    index
}

/// Whether an `@` path token at `start` is complete, still open, or invalid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtPathStatus {
    /// The token closed and its payload is usable.
    Complete,
    /// The opening `@` was seen but the path has not closed yet.
    Incomplete,
    /// The token closed but its suffix or payload breaks the grammar.
    Invalid,
}

/// Source offsets borrow the unchanged input. `end` includes any prose suffix;
/// `path_end` excludes the closing quote, and `quote_end` includes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtPathToken {
    /// Index of the `@`.
    pub start: usize,
    /// Index just past the token, including any prose suffix.
    pub end: usize,
    /// First byte of the path payload.
    pub path_start: usize,
    /// Last byte of the path payload, excluding a closing quote.
    pub path_end: usize,
    /// Index just past a closing quote, when quoted.
    pub quote_end: Option<usize>,
    /// Whether the token is complete, open, or invalid.
    pub status: AtPathStatus,
    /// Whether the payload arrived inside quotes.
    pub quoted: bool,
    /// Whether every backslash escape used only `\` or `"`.
    pub canonical_escapes: bool,
}

impl AtPathToken {
    fn incomplete(
        start: usize,
        end: usize,
        path_start: usize,
        path_end: usize,
        quoted: bool,
        canonical_escapes: bool,
    ) -> Self {
        Self {
            start,
            end,
            path_start,
            path_end,
            quote_end: None,
            status: AtPathStatus::Incomplete,
            quoted,
            canonical_escapes,
        }
    }
}

/// Parses one `@` path token starting at `start`.
#[must_use]
pub fn parse_at(text: &str, start: usize) -> Option<AtPathToken> {
    let bytes = text.as_bytes();
    if start >= bytes.len() || bytes[start] != b'@' {
        return None;
    }
    if start > 0 && !is_start_boundary(bytes[start - 1]) {
        return None;
    }

    let quoted = start + 1 < bytes.len() && bytes[start + 1] == b'"';
    let path_start = start + 1 + usize::from(quoted);

    if !quoted {
        let mut end = path_start;
        if end < bytes.len() && bytes[end] == b'\'' {
            end = token_end(text, path_start);
        } else {
            while end < bytes.len() && !is_separator(bytes[end]) {
                if bytes[end] == b'\\' && end + 1 < bytes.len() {
                    end += 1;
                }
                end += 1;
            }
        }
        let status = if end == path_start {
            AtPathStatus::Incomplete
        } else {
            AtPathStatus::Complete
        };
        return Some(AtPathToken {
            start,
            end,
            path_start,
            path_end: end,
            quote_end: None,
            status,
            quoted: false,
            canonical_escapes: true,
        });
    }

    let mut index = path_start;
    let mut canonical_escapes = true;
    while index < bytes.len() {
        let byte = bytes[index];
        if matches!(byte, b'\n' | b'\r' | b'\t') {
            break;
        }
        if byte == b'\\' {
            if index + 1 == bytes.len() {
                index = bytes.len();
                break;
            }
            let next = bytes[index + 1];
            if matches!(next, b'\n' | b'\r' | b'\t') {
                break;
            }
            canonical_escapes = canonical_escapes && matches!(next, b'\\' | b'"');
            index += 1;
        } else if byte == b'"' {
            let quote_end = index + 1;
            let end = token_end(text, quote_end);
            let payload = &text[path_start..index];
            let mut valid = index > path_start && is_terminal_safe(payload.as_bytes());
            for suffix in &text.as_bytes()[quote_end..end] {
                valid = valid && is_sentence_punctuation(*suffix);
            }
            return Some(AtPathToken {
                start,
                end,
                path_start,
                path_end: index,
                quote_end: Some(quote_end),
                status: if valid {
                    AtPathStatus::Complete
                } else {
                    AtPathStatus::Invalid
                },
                quoted: true,
                canonical_escapes,
            });
        }
        index += 1;
    }

    Some(AtPathToken::incomplete(
        start,
        index,
        path_start,
        index,
        true,
        canonical_escapes,
    ))
}

/// Walks every `@` path token in `text`.
#[derive(Debug, Clone, Copy)]
pub struct AtPathIterator<'t> {
    text: &'t str,
    offset: usize,
}

impl<'t> AtPathIterator<'t> {
    /// Starts at the beginning of `text`.
    #[must_use]
    pub const fn new(text: &'t str) -> Self {
        Self { text, offset: 0 }
    }
}

impl Iterator for AtPathIterator<'_> {
    type Item = AtPathToken;

    /// The next token, or nothing when the text is exhausted.
    fn next(&mut self) -> Option<Self::Item> {
        while self.offset < self.text.len() {
            if let Some(token) = parse_at(self.text, self.offset) {
                self.offset = token.end.max(self.offset + 1);
                return Some(token);
            }
            self.offset += 1;
        }
        None
    }
}

/// Why decoding a quoted payload failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtPathDecodeError {
    /// The payload is not terminal-safe once unescaped.
    InvalidPath,
    /// The output buffer is too small.
    NoSpaceLeft,
}

/// Decodes a quoted payload (without delimiters) into caller-owned storage.
///
/// Legacy escape-next-byte spelling is retained; no JSON or variable expansion.
pub fn decode_into<'a>(payload: &str, out: &'a mut [u8]) -> Result<&'a str, AtPathDecodeError> {
    if !is_terminal_safe(payload.as_bytes()) {
        return Err(AtPathDecodeError::InvalidPath);
    }
    let bytes = payload.as_bytes();
    let mut index = 0;
    let mut written = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index += 1;
            if index == bytes.len() {
                return Err(AtPathDecodeError::InvalidPath);
            }
        }
        if written == out.len() {
            return Err(AtPathDecodeError::NoSpaceLeft);
        }
        out[written] = bytes[index];
        written += 1;
        index += 1;
    }
    Ok(std::str::from_utf8(&out[..written]).expect("terminal-safe bytes are utf-8"))
}

/// Decodes a quoted payload into a new string.
pub fn decode(payload: &str) -> Result<String, AtPathDecodeError> {
    let mut buffer = vec![0_u8; payload.len()];
    Ok(decode_into(payload, &mut buffer)?.to_owned())
}

/// A path-completion query anchored at an `@` token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AtPathQuery<'t> {
    /// Raw payload prefix, not the decoded lookup key.
    pub query: &'t str,
    /// Index of the `@` that opened this token.
    pub at_offset: usize,
    /// First byte of the path payload.
    pub token_start: usize,
    /// Last byte to replace when a completion lands.
    pub replace_end: usize,
    /// Whether the payload is quoted.
    pub quoted: bool,
}

impl<'t> AtPathQuery<'t> {
    /// The lookup prefix, decoding quoted payloads when needed.
    pub fn decoded_query<'a>(&self, out: &'a mut [u8]) -> Result<&'a str, AtPathDecodeError> {
        if self.quoted {
            decode_into(self.query, out)
        } else if out.len() < self.query.len() {
            Err(AtPathDecodeError::NoSpaceLeft)
        } else {
            out[..self.query.len()].copy_from_slice(self.query.as_bytes());
            Ok(std::str::from_utf8(&out[..self.query.len()]).expect("terminal-safe query"))
        }
    }
}

/// The completion query active at `cursor`, if any.
#[must_use]
pub fn query_at(text: &str, cursor: usize) -> Option<AtPathQuery<'_>> {
    if cursor > text.len() {
        return None;
    }
    for token in AtPathIterator::new(text) {
        if cursor < token.path_start {
            return None;
        }
        if cursor > token.path_end {
            continue;
        }
        if token.status == AtPathStatus::Invalid {
            return None;
        }
        let prefix = &text[token.path_start..cursor];
        if !is_terminal_safe(prefix.as_bytes()) {
            return None;
        }
        if !token.quoted {
            for byte in prefix.bytes() {
                if is_separator(byte) {
                    return None;
                }
            }
        }
        return Some(AtPathQuery {
            query: prefix,
            at_offset: token.start,
            token_start: token.path_start,
            replace_end: token.quote_end.unwrap_or(cursor),
            quoted: token.quoted,
        });
    }
    None
}

/// Whether inserting at `cursor` edits an existing path payload.
#[must_use]
pub fn contains_position(text: &str, cursor: usize) -> bool {
    for path in AtPathIterator::new(text) {
        if cursor < path.path_start {
            return false;
        }
        let end = if path.quoted && path.status == AtPathStatus::Complete {
            path.path_end
        } else {
            path.end
        };
        if cursor <= end {
            return true;
        }
    }
    false
}

/// Options for writing an `@` path token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AtPathEncodeOptions {
    /// Force quoting even when the path would survive bare.
    pub quoted: bool,
    /// Append a trailing directory separator inside the token.
    pub directory: bool,
    /// Prefix a leading `~` with `./` so it stays workspace-relative.
    pub workspace_relative: bool,
}

/// Why encoding a path into an `@` token failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtPathEncodeError {
    /// The path cannot be represented in the grammar.
    InvalidPath,
}

/// Returns caller-owned `@` text, without a trailing composer separator.
pub fn encode(path: &str, options: AtPathEncodeOptions) -> Result<String, AtPathEncodeError> {
    if !is_representable(path) {
        return Err(AtPathEncodeError::InvalidPath);
    }
    let quote = options.quoted || path_needs_quotes(path);
    let prefix_relative = options.workspace_relative && path.starts_with('~');
    let extra_escapes = if quote {
        path.bytes().filter(|byte| matches!(byte, b'\\' | b'"')).count()
    } else {
        0
    };
    let mut out = String::with_capacity(
        1 + usize::from(quote) * 2
            + usize::from(options.directory)
            + usize::from(prefix_relative) * 2
            + path.len()
            + extra_escapes,
    );
    out.push('@');
    if quote {
        out.push('"');
    }
    if prefix_relative {
        out.push_str("./");
    }
    for ch in path.chars() {
        if quote && matches!(ch, '\\' | '"') {
            out.push('\\');
        }
        out.push(ch);
    }
    if options.directory {
        out.push('/');
    }
    if quote && !options.directory {
        out.push('"');
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
