//! A fetched page, reduced to the markdown a reader can actually use.
//!
//! Bytes in, bytes out. The ceiling is counted in bytes and is free to land in
//! the middle of a multi-byte character, so the result is a `Vec<u8>` rather
//! than a `String`. Calling it a `String` would be a promise the ceiling breaks.

use trogonai_harness_text::ascii::is_whitespace;

mod constants;
pub use constants::DEFAULT_MAX_OUTPUT_BYTES;
use constants::{ATTRIBUTE_DECODE_SLACK, MAX_ENTITY_SCAN_BYTES, MAX_TAG_NAME_BYTES, TAG_NAMES_ARE_ASCII};

/// How much markdown the caller is willing to be handed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    max_output_bytes: usize,
}

impl Options {
    /// At most `max_output_bytes` bytes of markdown, title included.
    #[must_use]
    pub const fn bounded(max_output_bytes: usize) -> Self {
        Self { max_output_bytes }
    }

    /// The ceiling this asks for.
    #[must_use]
    pub const fn max_output_bytes(self) -> usize {
        self.max_output_bytes
    }
}

impl Default for Options {
    fn default() -> Self {
        Self::bounded(DEFAULT_MAX_OUTPUT_BYTES)
    }
}

/// Reduces `html` to markdown, stopping at the ceiling `options` sets.
///
/// The page's `<title>`, if it had one, becomes a leading `# ` heading, so the
/// reader knows what they are looking at even when the body never says.
#[must_use]
pub fn convert(html: &[u8], options: Options) -> Vec<u8> {
    let mut parser = Parser::new(options.max_output_bytes());
    parser.run(html);
    parser.out
}

/// A link that has been opened and whose text is still arriving.
///
/// The text has no owner while no link is open, which is why it lives here
/// rather than beside the parser's other buffers: an `<a>` with no `href` opens
/// nothing, and its text belongs in the document like anyone else's.
#[derive(Debug)]
struct ActiveLink {
    href: Vec<u8>,
    text: Vec<u8>,
}

/// Which digits a numeric character reference is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NumericBase {
    Decimal,
    Hexadecimal,
}

impl NumericBase {
    const fn radix(self) -> u32 {
        match self {
            Self::Decimal => 10,
            Self::Hexadecimal => 16,
        }
    }

    const fn accepts(self, byte: u8) -> bool {
        match self {
            Self::Decimal => byte.is_ascii_digit(),
            Self::Hexadecimal => byte.is_ascii_hexdigit(),
        }
    }
}

/// A tag name, lowercased and clipped to what is worth comparing.
struct TagName {
    bytes: [u8; MAX_TAG_NAME_BYTES],
    len: usize,
}

impl TagName {
    fn lowercased(raw: &[u8]) -> Self {
        let len = raw.len().min(MAX_TAG_NAME_BYTES);
        let mut bytes = [0; MAX_TAG_NAME_BYTES];
        for (slot, byte) in bytes.iter_mut().zip(&raw[..len]) {
            *slot = byte.to_ascii_lowercase();
        }
        Self { bytes, len }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).expect(TAG_NAMES_ARE_ASCII)
    }
}

#[derive(Debug)]
struct Parser {
    out: Vec<u8>,
    title: Vec<u8>,
    link: Option<ActiveLink>,
    max_output_bytes: usize,
    suppress_depth: usize,
    title_active: bool,
    pre_depth: usize,
    table_cell_open: bool,
    last_was_space: bool,
}

impl Parser {
    fn new(max_output_bytes: usize) -> Self {
        Self {
            out: Vec::new(),
            title: Vec::new(),
            link: None,
            max_output_bytes,
            suppress_depth: 0,
            title_active: false,
            pre_depth: 0,
            table_cell_open: false,
            last_was_space: true,
        }
    }

    fn run(&mut self, html: &[u8]) {
        let mut index = 0;
        while index < html.len() && !self.is_full() {
            if html[index] != b'<' {
                let next = find_byte(&html[index..], b'<').unwrap_or(html.len() - index);
                self.append_text(&html[index..index + next]);
                index += next;
                continue;
            }

            if html[index..].starts_with(b"<!--") {
                let Some(end) = find_slice(&html[index + 4..], b"-->") else {
                    index = html.len();
                    continue;
                };
                index += 4 + end + 3;
                continue;
            }

            let Some(tag_end) = find_byte(&html[index..], b'>') else {
                self.append_text(&html[index..]);
                break;
            };
            self.handle_tag(&html[index + 1..index + tag_end]);
            index += tag_end + 1;
        }
        self.trim_trailing_whitespace();
        self.prepend_title();
        self.trim_trailing_whitespace();
        if !self.out.is_empty() {
            self.append_byte(b'\n');
        }
    }

    fn handle_tag(&mut self, raw_tag: &[u8]) {
        let mut tag = trim_tag_space(raw_tag);
        let Some(&first) = tag.first() else { return };
        if first == b'!' || first == b'?' {
            return;
        }

        let closing = first == b'/';
        if closing {
            tag = trim_tag_space(&tag[1..]);
        }
        let self_closing = tag.last() == Some(&b'/');
        if self_closing {
            tag = trim_tag_space_end(&tag[..tag.len() - 1]);
        }

        let name_end = tag_name_end(tag);
        if name_end == 0 {
            return;
        }
        let attrs = &tag[name_end..];
        let lowered = TagName::lowercased(&tag[..name_end]);
        let name = lowered.as_str();

        if name == "title" {
            if closing {
                self.title_active = false;
            } else if !self_closing && self.title.is_empty() {
                self.title_active = true;
            }
            return;
        }

        if is_suppressed_tag(name) {
            if closing {
                self.suppress_depth = self.suppress_depth.saturating_sub(1);
            } else if !self_closing {
                self.suppress_depth += 1;
            }
            return;
        }
        if self.suppress_depth > 0 {
            return;
        }

        if let Some(level) = heading_level(name) {
            self.block_break();
            if !closing {
                for _ in 0..level {
                    self.append_byte(b'#');
                }
                self.append_byte(b' ');
            }
            return;
        }

        match name {
            "p" | "div" | "section" | "article" | "main" | "header" | "footer" | "blockquote" | "ul" | "ol" => {
                self.block_break()
            }
            "br" => self.soft_break(),
            "li" => {
                self.block_break();
                if !closing {
                    self.append_slice(b"- ");
                }
            }
            "a" => {
                if closing {
                    self.flush_link();
                } else if self.link.is_none() {
                    self.link = attribute_value(attrs, b"href").map(|href| ActiveLink { href, text: Vec::new() });
                }
            }
            "code" => {
                if self.pre_depth == 0 {
                    self.append_byte(b'`');
                }
            }
            "pre" => {
                if closing {
                    self.pre_depth = self.pre_depth.saturating_sub(1);
                    self.trim_trailing_whitespace();
                    self.append_slice(b"\n```");
                    self.block_break();
                } else {
                    self.block_break();
                    self.append_slice(b"```\n");
                    self.pre_depth += 1;
                }
            }
            "tr" => {
                if closing {
                    self.close_table_cell();
                    self.append_byte(b'|');
                }
                self.block_break();
            }
            "th" | "td" => {
                if closing {
                    self.close_table_cell();
                } else {
                    self.append_slice(b"| ");
                    self.table_cell_open = true;
                }
            }
            "img" => {
                if !closing && let Some(alt) = attribute_value(attrs, b"alt") {
                    self.append_text(&alt);
                }
            }
            _ => {}
        }
    }

    fn close_table_cell(&mut self) {
        if self.table_cell_open {
            self.append_byte(b' ');
            self.table_cell_open = false;
        }
    }

    fn append_text(&mut self, raw: &[u8]) {
        if self.title_active {
            self.append_title_text(raw);
            return;
        }
        if self.suppress_depth > 0 {
            return;
        }

        let mut index = 0;
        while index < raw.len() && !self.is_full() {
            if raw[index] == b'&' && self.append_entity(raw, &mut index) {
                continue;
            }
            let byte = raw[index];
            index += 1;
            if self.pre_depth > 0 {
                self.append_byte(byte);
            } else if is_whitespace(byte) {
                self.append_space();
            } else {
                self.append_byte(byte);
            }
        }
    }

    fn append_title_text(&mut self, raw: &[u8]) {
        let mut index = 0;
        while index < raw.len() && self.title.len() < self.max_output_bytes {
            let start = index;
            index += 1;
            let mut encoded = [0; 4];
            let mut bytes: &[u8] = &raw[start..index];
            if raw[start] == b'&'
                && let Some(end) = entity_end(raw, start)
            {
                index = end + 1;
                bytes = match decoded_entity(&raw[start + 1..end]) {
                    Some(Entity::Character(character)) => character.encode_utf8(&mut encoded).as_bytes(),
                    Some(Entity::Named(value)) => value.as_bytes(),
                    None => &raw[start..=end],
                };
            }
            for byte in bytes {
                self.append_title_byte(*byte);
            }
        }
    }

    fn append_title_byte(&mut self, byte: u8) {
        if self.title.len() >= self.max_output_bytes {
            return;
        }
        if is_whitespace(byte) {
            if self.title.last().is_some_and(|last| *last != b' ') {
                self.title.push(b' ');
            }
        } else {
            self.title.push(byte);
        }
    }

    /// Writes the entity starting at `index`, and answers whether there was one.
    ///
    /// An `&` with no semicolon close by is not an entity, it is an ampersand,
    /// and the caller goes on to write it as the ordinary byte it is.
    fn append_entity(&mut self, raw: &[u8], index: &mut usize) -> bool {
        let start = *index;
        let Some(end) = entity_end(raw, start) else {
            return false;
        };
        *index = end + 1;

        match decoded_entity(&raw[start + 1..end]) {
            Some(Entity::Character(character)) => {
                let mut encoded = [0; 4];
                self.append_slice(character.encode_utf8(&mut encoded).as_bytes());
            }
            Some(Entity::Named(value)) => self.append_slice(value.as_bytes()),
            None => self.append_slice(&raw[start..=end]),
        }
        true
    }

    fn append_space(&mut self) {
        if self.last_was_space {
            return;
        }
        self.append_byte(b' ');
    }

    fn block_break(&mut self) {
        self.trim_trailing_inline_whitespace();
        if self.out.is_empty() || self.out.ends_with(b"\n\n") {
            return;
        }
        if self.out.ends_with(b"\n") {
            self.append_byte(b'\n');
        } else {
            self.append_slice(b"\n\n");
        }
    }

    fn soft_break(&mut self) {
        self.trim_trailing_inline_whitespace();
        if self.out.is_empty() || self.out.ends_with(b"\n") {
            return;
        }
        self.append_byte(b'\n');
    }

    fn flush_link(&mut self) {
        let Some(mut link) = self.link.take() else {
            return;
        };
        trim_ends(&mut link.text);
        if link.text.is_empty() {
            return;
        }
        self.append_byte(b'[');
        self.append_slice(&link.text);
        self.append_slice(b"](");
        self.append_slice(&link.href);
        self.append_byte(b')');
    }

    fn append_byte(&mut self, byte: u8) {
        self.append_slice(&[byte]);
    }

    /// Writes as much of `bytes` as the ceiling still allows.
    ///
    /// Text inside an open link is held back for the link's label instead, but
    /// it is still charged against the same ceiling: the label is on its way to
    /// the output, so letting it grow unbilled would let a page carry more than
    /// the caller asked for.
    fn append_slice(&mut self, bytes: &[u8]) {
        if bytes.is_empty() || self.is_full() {
            return;
        }
        let take = bytes.len().min(self.max_output_bytes - self.out.len());
        let written = &bytes[..take];
        if self.pre_depth == 0
            && let Some(link) = self.link.as_mut()
        {
            link.text.extend_from_slice(written);
        } else {
            self.out.extend_from_slice(written);
        }
        if let Some(last) = written.last() {
            self.last_was_space = is_whitespace(*last);
        }
    }

    fn is_full(&self) -> bool {
        self.out.len() >= self.max_output_bytes
    }

    fn trim_trailing_whitespace(&mut self) {
        while self.out.last().is_some_and(|last| is_whitespace(*last)) {
            self.out.pop();
        }
        self.last_was_space = true;
    }

    fn trim_trailing_inline_whitespace(&mut self) {
        while self.out.last().is_some_and(|last| matches!(*last, b' ' | b'\t')) {
            self.out.pop();
        }
        self.last_was_space = self.out.last().is_none_or(|last| is_whitespace(*last));
    }

    /// Moves the page's title in front of everything the body produced.
    ///
    /// The title is written first and the body follows, so a ceiling too small
    /// for both keeps the title: a reader who gets one line should get the line
    /// that says what the page was.
    fn prepend_title(&mut self) {
        trim_ends(&mut self.title);
        if self.title.is_empty() || self.max_output_bytes == 0 {
            return;
        }

        let mut merged = Vec::new();
        append_within_limit(&mut merged, b"# ", self.max_output_bytes);
        append_within_limit(&mut merged, &self.title, self.max_output_bytes);
        if !self.out.is_empty() {
            append_within_limit(&mut merged, b"\n\n", self.max_output_bytes);
            append_within_limit(&mut merged, &self.out, self.max_output_bytes);
        }
        self.out = merged;
    }
}

/// What an entity between `&` and `;` turned out to mean.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Entity {
    /// A numeric character reference, already checked to be a real character.
    Character(char),
    /// One of the names this port knows.
    Named(&'static str),
}

fn decoded_entity(entity: &[u8]) -> Option<Entity> {
    if let Some(character) = decode_numeric_entity(entity) {
        return Some(Entity::Character(character));
    }
    named_entity(entity).map(Entity::Named)
}

/// Where the semicolon closing an entity that starts at `start` sits.
fn entity_end(raw: &[u8], start: usize) -> Option<usize> {
    let window = &raw[start..raw.len().min(start + MAX_ENTITY_SCAN_BYTES)];
    find_byte(window, b';').map(|offset| start + offset)
}

fn append_within_limit(output: &mut Vec<u8>, bytes: &[u8], max_output_bytes: usize) {
    let take = bytes.len().min(max_output_bytes - output.len());
    output.extend_from_slice(&bytes[..take]);
}

fn trim_ends(bytes: &mut Vec<u8>) {
    while bytes.last().is_some_and(|last| is_whitespace(*last)) {
        bytes.pop();
    }
    let leading = bytes
        .iter()
        .position(|byte| !is_whitespace(*byte))
        .unwrap_or(bytes.len());
    bytes.drain(..leading);
}

fn find_byte(haystack: &[u8], needle: u8) -> Option<usize> {
    haystack.iter().position(|byte| *byte == needle)
}

fn find_slice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

const fn is_tag_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n')
}

fn trim_tag_space(mut bytes: &[u8]) -> &[u8] {
    while let [first, rest @ ..] = bytes
        && is_tag_space(*first)
    {
        bytes = rest;
    }
    trim_tag_space_end(bytes)
}

fn trim_tag_space_end(mut bytes: &[u8]) -> &[u8] {
    while let [rest @ .., last] = bytes
        && is_tag_space(*last)
    {
        bytes = rest;
    }
    bytes
}

fn tag_name_end(tag: &[u8]) -> usize {
    tag.iter()
        .position(|byte| !byte.is_ascii_alphanumeric())
        .unwrap_or(tag.len())
}

fn is_suppressed_tag(name: &str) -> bool {
    matches!(
        name,
        "script" | "style" | "head" | "noscript" | "template" | "svg" | "canvas"
    )
}

fn heading_level(name: &str) -> Option<u8> {
    let bytes = name.as_bytes();
    if bytes.len() != 2 || bytes[0] != b'h' {
        return None;
    }
    match bytes[1] {
        digit @ b'1'..=b'6' => Some(digit - b'0'),
        _ => None,
    }
}

/// The value of `wanted_name` in `attrs`, with its entities already decoded.
///
/// Attribute syntax in the wild is not the syntax in the specification: values
/// come quoted with either quote or with none at all, names come with junk
/// between them, and a run of bytes that is neither is skipped rather than
/// treated as an error.
fn attribute_value(attrs: &[u8], wanted_name: &[u8]) -> Option<Vec<u8>> {
    let mut index = 0;
    while index < attrs.len() {
        while index < attrs.len() && is_whitespace(attrs[index]) {
            index += 1;
        }
        let name_start = index;
        while index < attrs.len() && is_attribute_name_byte(attrs[index]) {
            index += 1;
        }
        if index == name_start {
            index += 1;
            continue;
        }
        let name = &attrs[name_start..index];

        while index < attrs.len() && is_whitespace(attrs[index]) {
            index += 1;
        }
        if index >= attrs.len() || attrs[index] != b'=' {
            continue;
        }
        index += 1;
        while index < attrs.len() && is_whitespace(attrs[index]) {
            index += 1;
        }
        if index >= attrs.len() {
            break;
        }

        let quote = attrs[index];
        let quoted = quote == b'"' || quote == b'\'';
        if quoted {
            index += 1;
        }
        let value_start = index;
        while index < attrs.len()
            && if quoted {
                attrs[index] != quote
            } else {
                !is_whitespace(attrs[index])
            }
        {
            index += 1;
        }
        let value_end = index;
        if index < attrs.len() && (attrs[index] == b'"' || attrs[index] == b'\'') {
            index += 1;
        }

        if !name.eq_ignore_ascii_case(wanted_name) {
            continue;
        }
        let mut decoded = Parser::new(value_end - value_start + ATTRIBUTE_DECODE_SLACK);
        decoded.append_text(&attrs[value_start..value_end]);
        return Some(decoded.out);
    }
    None
}

const fn is_attribute_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
}

/// The character `#41;` or `#x29;` names, if it names one at all.
///
/// The digits are checked before they are parsed, so that only the digits of
/// the base in question are accepted. A character reference is not an integer
/// literal, and nothing else about the surrounding language belongs in it.
fn decode_numeric_entity(entity: &[u8]) -> Option<char> {
    if entity.len() < 2 || entity[0] != b'#' {
        return None;
    }
    let (base, digits) = if entity.len() > 2 && (entity[1] == b'x' || entity[1] == b'X') {
        (NumericBase::Hexadecimal, &entity[2..])
    } else {
        (NumericBase::Decimal, &entity[1..])
    };
    if digits.is_empty() || !digits.iter().all(|byte| base.accepts(*byte)) {
        return None;
    }
    let text = core::str::from_utf8(digits).ok()?;
    let value = u32::from_str_radix(text, base.radix()).ok()?;
    if value == 0 {
        return None;
    }
    char::from_u32(value)
}

fn named_entity(entity: &[u8]) -> Option<&'static str> {
    const ENTITIES: &[(&[u8], &str)] = &[
        (b"amp", "&"),
        (b"lt", "<"),
        (b"gt", ">"),
        (b"quot", "\""),
        (b"apos", "'"),
        (b"nbsp", " "),
        (b"copy", "\u{a9}"),
        (b"reg", "\u{ae}"),
        (b"trade", "\u{2122}"),
        (b"mdash", "\u{2014}"),
        (b"ndash", "\u{2013}"),
        (b"hellip", "\u{2026}"),
        (b"lsquo", "\u{2018}"),
        (b"rsquo", "\u{2019}"),
        (b"ldquo", "\u{201c}"),
        (b"rdquo", "\u{201d}"),
        (b"laquo", "\u{ab}"),
        (b"raquo", "\u{bb}"),
        (b"times", "\u{d7}"),
        (b"divide", "\u{f7}"),
        (b"bull", "\u{2022}"),
        (b"middot", "\u{b7}"),
        (b"sect", "\u{a7}"),
        (b"para", "\u{b6}"),
        (b"deg", "\u{b0}"),
        (b"plusmn", "\u{b1}"),
        (b"euro", "\u{20ac}"),
        (b"pound", "\u{a3}"),
        (b"yen", "\u{a5}"),
        (b"cent", "\u{a2}"),
    ];
    ENTITIES
        .iter()
        .find(|(name, _)| *name == entity)
        .map(|(_, value)| *value)
}

#[cfg(test)]
mod tests;
