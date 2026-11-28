//! Markdown inside a line, rendered to terminal escapes.
//!
//! Links are the one place where being wrong is expensive: a URL written into an
//! OSC 8 wrapper that contains a control byte ends the wrapper early and leaves
//! the rest of it as instructions to the terminal. Every destination is checked
//! before it is written, and a bracketed run that looked like a link but was not
//! suppresses link parsing over the span it covered, so the same bytes are not
//! offered to a second parser that judges them differently.

use crate::ascii;
use crate::markdown::{
    is_escaped_punctuation_at, is_trailing_bare_url_byte, is_word_byte, skip_inline_spaces, without_punctuation_escapes,
};
use crate::markdown_ansi::{
    BOLD_CLOSE, BOLD_OPEN, ITALIC_CLOSE, ITALIC_OPEN, MAX_LINK_URL_BYTES, STRIKE_CLOSE, STRIKE_OPEN, Theme,
    UNDERLINE_CLOSE, UNDERLINE_OPEN, closing_for, write_dim,
};
use crate::markdown_payload::{FootnoteNumber, FootnoteSink, SinkFailure};
use crate::unicode_classes;

/// Hands out the identifiers that tie an OSC 8 link's two halves together.
///
/// A terminal treats two links sharing an identifier as one underlined run, so
/// every link written gets its own. The count wraps rather than saturating,
/// because a repeat after four billion links is a cosmetic collision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LinkIds(u32);

impl LinkIds {
    /// A counter that has handed out nothing yet.
    #[must_use]
    pub const fn new() -> Self {
        Self(0)
    }

    fn take(&mut self) -> u32 {
        let id = self.0;
        self.0 = self.0.wrapping_add(1);
        id
    }
}

/// Whether the text a link sits in was itself underlined.
///
/// A link closes underline when it ends, which would otherwise strip the
/// underline from the rest of a line that was underlined for another reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SurroundingUnderline {
    /// Nothing to put back.
    #[default]
    Absent,
    /// Reopen underline once the link has closed it.
    Present,
}

/// Renders the text of one line.
pub struct Inline<'a> {
    /// Which greys read against the terminal's background.
    pub theme: Theme,
    /// What to restore after a link closes underline.
    pub underline: SurroundingUnderline,
    /// Who numbers footnote references, when anything does. A renderer without
    /// one leaves `[^label]` as the text it is.
    pub footnotes: Option<&'a mut dyn FootnoteSink>,
    /// Where OSC 8 identifiers come from, shared across every line of the same
    /// rendering so no two links collide.
    pub link_ids: &'a mut LinkIds,
}

impl<'a> Inline<'a> {
    /// A renderer with no footnotes and nothing to restore after a link.
    pub fn new(theme: Theme, link_ids: &'a mut LinkIds) -> Self {
        Self {
            theme,
            underline: SurroundingUnderline::Absent,
            footnotes: None,
            link_ids,
        }
    }

    /// Renders `text`, appending to `out`.
    pub fn write(&mut self, text: &str, out: &mut String) -> Result<(), SinkFailure> {
        let options = InlineOptions {
            restore_underline_after_link: self.underline == SurroundingUnderline::Present,
            suppress_bold: false,
        };
        let mut tokens = Vec::new();
        if let Some(sink) = self.footnotes.as_mut() {
            tokenize(text, &mut tokens, Some(*sink))?;
        } else {
            tokenize(text, &mut tokens, None)?;
        }
        let mut matches = Vec::new();
        match_delimiters(&mut tokens, &mut matches);
        emit_tokens(text, &tokens, &matches, out, options, &self.theme, self.link_ids);
        Ok(())
    }

    /// Renders `text` with its bold markers taken out rather than honoured.
    ///
    /// For lines already drawn bold, where a second layer of bold would end the
    /// first one partway through.
    pub fn write_without_bold(&mut self, text: &str, out: &mut String) -> Result<(), SinkFailure> {
        let options = InlineOptions {
            restore_underline_after_link: self.underline == SurroundingUnderline::Present,
            suppress_bold: true,
        };
        let mut tokens = Vec::new();
        if let Some(sink) = self.footnotes.as_mut() {
            tokenize(text, &mut tokens, Some(*sink))?;
        } else {
            tokenize(text, &mut tokens, None)?;
        }
        let mut matches = Vec::new();
        match_delimiters(&mut tokens, &mut matches);
        emit_tokens(text, &tokens, &matches, out, options, &self.theme, self.link_ids);
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct InlineOptions {
    restore_underline_after_link: bool,
    suppress_bold: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmphasisStyle {
    Bold,
    Italic,
    Strike,
}

#[derive(Debug, Clone, Copy)]
struct Delimiter {
    marker: u8,
    start: usize,
    orig_len: usize,
    remaining: usize,
    can_open: bool,
    can_close: bool,
    open_head: Option<u32>,
    close_head: Option<u32>,
    close_tail: Option<u32>,
}

#[derive(Debug, Clone, Copy)]
struct DecodedEntity {
    utf8: [u8; 4],
    len: usize,
    end: usize,
}

#[derive(Debug, Clone, Copy)]
struct EmphasisMatch {
    style: EmphasisStyle,
    next_open: Option<u32>,
    next_close: Option<u32>,
}

enum InlineToken<'a> {
    Text(&'a str),
    Entity(DecodedEntity),
    Code(&'a str),
    Link {
        link: InlineLink<'a>,
        visible_prefix: Option<&'static str>,
    },
    Footnote(FootnoteNumber),
    Delimiter(Delimiter),
}

fn tokenize<'a>(
    text: &'a str,
    tokens: &mut Vec<InlineToken<'a>>,
    mut footnotes: Option<&mut dyn FootnoteSink>,
) -> Result<(), SinkFailure> {
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut literal_start = 0;
    let mut link_admission_suppressed_until = 0;
    let last_close_bracket = bytes.iter().rposition(|byte| *byte == b']');
    let mut next_close_bracket = None;
    let mut opening_delimiter_end = 0;

    while index < bytes.len() {
        let byte = bytes[index];
        let after_opening_delimiter = index > 0 && opening_delimiter_end == index;
        if let Some(last) = last_close_bracket
            && index <= last
            && next_close_bracket.is_none_or(|close| close < index)
        {
            next_close_bracket = bytes[index..].iter().position(|b| *b == b']').map(|pos| index + pos);
        }
        let bracket_link_possible = next_close_bracket
            .is_some_and(|close| close >= index && close + 1 < bytes.len() && bytes[close + 1] == b'(');

        if byte == b'`' {
            if let Some(span) = code_span_at(text, index) {
                flush_literal(text, tokens, literal_start, index);
                tokens.push(InlineToken::Code(&text[span.content_start..span.content_end]));
                index = span.end;
                literal_start = index;
                continue;
            }
            index += backtick_run_length(text, index);
            continue;
        }

        if byte == b'&'
            && let Some(entity) = decode_entity(text, index)
        {
            flush_literal(text, tokens, literal_start, index);
            tokens.push(InlineToken::Entity(entity));
            index = entity.end;
            literal_start = index;
            continue;
        }

        if byte == b'\\' && index + 1 < bytes.len() && is_escaped_punctuation_at(text, index + 1) {
            flush_literal(text, tokens, literal_start, index);
            let escaped = bytes[index + 1];
            if escaped == b'<' {
                link_admission_suppressed_until =
                    link_admission_suppressed_until.max(angle_autolink_candidate_end(text, index + 1));
            }
            if bracket_link_possible
                && escaped == b'!'
                && index + 2 < bytes.len()
                && bytes[index + 2] == b'['
                && let Some(candidate_end) = malformed_link_candidate_end(text, index + 2)
            {
                tokens.push(InlineToken::Text(&text[index + 1..candidate_end]));
                link_admission_suppressed_until = link_admission_suppressed_until.max(candidate_end);
                index = candidate_end;
                literal_start = index;
                continue;
            }
            if bracket_link_possible
                && escaped == b'['
                && let Some(candidate_end) = malformed_link_candidate_end(text, index + 1)
            {
                link_admission_suppressed_until = link_admission_suppressed_until.max(candidate_end);
            }
            tokens.push(InlineToken::Text(&text[index + 1..index + 2]));
            index += 2;
            literal_start = index;
            continue;
        }

        if bracket_link_possible
            && index >= link_admission_suppressed_until
            && byte == b'!'
            && index + 1 < bytes.len()
            && bytes[index + 1] == b'['
        {
            if let Some(image) = parse_image(text, index) {
                flush_literal(text, tokens, literal_start, index);
                tokens.push(InlineToken::Link {
                    link: image,
                    visible_prefix: Some("\u{25a7} "),
                });
                index = image.end;
                literal_start = index;
                continue;
            }
            if let Some(candidate_end) = malformed_link_candidate_end(text, index + 1) {
                link_admission_suppressed_until = link_admission_suppressed_until.max(candidate_end);
            }
        }

        if byte == b'['
            && let Some(close) = next_close_bracket
            && let Some(sink) = footnotes.as_deref_mut()
            && let Some(reference) = parse_footnote_reference(text, index, close)
        {
            flush_literal(text, tokens, literal_start, index);
            let number = sink.register(reference.label)?;
            tokens.push(InlineToken::Footnote(number));
            index = reference.end;
            literal_start = index;
            continue;
        }

        if bracket_link_possible && index >= link_admission_suppressed_until && byte == b'[' {
            if let Some(link) = parse_bracket_link(text, index) {
                flush_literal(text, tokens, literal_start, index);
                tokens.push(InlineToken::Link {
                    link,
                    visible_prefix: None,
                });
                index = link.end;
                literal_start = index;
                continue;
            }
            if let Some(candidate_end) = malformed_link_candidate_end(text, index) {
                link_admission_suppressed_until = link_admission_suppressed_until.max(candidate_end);
            }
        }

        if index >= link_admission_suppressed_until && byte == b'<' {
            if let Some(link) = parse_angle_autolink(text, index) {
                flush_literal(text, tokens, literal_start, index);
                tokens.push(InlineToken::Link {
                    link,
                    visible_prefix: None,
                });
                index = link.end;
                literal_start = index;
                continue;
            }
            link_admission_suppressed_until =
                link_admission_suppressed_until.max(angle_autolink_candidate_end(text, index));
        }

        if index >= link_admission_suppressed_until
            && let Some(link) = parse_bare_url(text, index, after_opening_delimiter)
        {
            flush_literal(text, tokens, literal_start, index);
            tokens.push(InlineToken::Link {
                link,
                visible_prefix: None,
            });
            index = link.end;
            literal_start = index;
            continue;
        }

        if matches!(byte, b'*' | b'_' | b'~') {
            let run_end = marker_run_end(text, index);
            if let Some(delimiter) = delimiter_at(text, index, run_end) {
                flush_literal(text, tokens, literal_start, index);
                tokens.push(InlineToken::Delimiter(delimiter));
                literal_start = run_end;
                if delimiter.can_open {
                    opening_delimiter_end = run_end;
                }
            }
            index = run_end;
            continue;
        }

        index += next_character_len(text, index);
    }
    flush_literal(text, tokens, literal_start, text.len());
    Ok(())
}

fn next_character_len(text: &str, index: usize) -> usize {
    text[index..].chars().next().map_or(1, char::len_utf8)
}

fn flush_literal<'a>(text: &'a str, tokens: &mut Vec<InlineToken<'a>>, start: usize, end: usize) {
    if end > start {
        tokens.push(InlineToken::Text(&text[start..end]));
    }
}

fn marker_run_end(text: &str, index: usize) -> usize {
    let marker = text.as_bytes()[index];
    let mut end = index;
    while end < text.len() && text.as_bytes()[end] == marker {
        end += 1;
    }
    end
}

fn delimiter_at(text: &str, start: usize, end: usize) -> Option<Delimiter> {
    let marker = text.as_bytes()[start];
    let len = end - start;
    if marker == b'~' && len != 2 {
        return None;
    }

    let before = codepoint_before(text, start);
    let after = codepoint_at(text, end);
    let before_space = is_flanking_whitespace(before);
    let after_space = is_flanking_whitespace(after);
    let before_punct = is_flanking_punctuation(before);
    let after_punct = is_flanking_punctuation(after);

    let left_flanking = !after_space && (!after_punct || before_space || before_punct);
    let right_flanking = !before_space && (!before_punct || after_space || after_punct);

    let mut can_open = left_flanking;
    let mut can_close = right_flanking;
    if marker == b'_' {
        can_open = left_flanking && (!right_flanking || before_punct);
        can_close = right_flanking && (!left_flanking || after_punct);
    }
    if !can_open && !can_close {
        return None;
    }
    Some(Delimiter {
        marker,
        start,
        orig_len: len,
        remaining: len,
        can_open,
        can_close,
        open_head: None,
        close_head: None,
        close_tail: None,
    })
}

fn codepoint_before(text: &str, index: usize) -> u32 {
    if index == 0 {
        return u32::from(b' ');
    }
    let bytes = text.as_bytes();
    let mut start = index - 1;
    let mut steps = 0;
    while start > 0 && steps < 3 && bytes[start] & 0xC0 == 0x80 {
        start -= 1;
        steps += 1;
    }
    u32::from(text[start..index].chars().next().unwrap_or(' '))
}

fn codepoint_at(text: &str, index: usize) -> u32 {
    if index >= text.len() {
        return u32::from(b' ');
    }
    u32::from(text[index..].chars().next().unwrap_or(' '))
}

fn is_flanking_whitespace(cp: u32) -> bool {
    unicode_classes::is_whitespace(cp)
}

fn is_flanking_punctuation(cp: u32) -> bool {
    unicode_classes::is_punctuation_or_symbol(cp)
}

fn match_delimiters(tokens: &mut [InlineToken<'_>], matches: &mut Vec<EmphasisMatch>) {
    struct StackEntry {
        token: u32,
        seq: u32,
    }
    let mut stack: Vec<StackEntry> = Vec::new();
    let mut next_seq = 1_u32;
    let mut openers_bottom = [[[0_u32; 3]; 2]; 3];

    for token_index in 0..tokens.len() {
        let can_close = matches!(tokens[token_index], InlineToken::Delimiter(d) if d.can_close);
        if can_close {
            let marker = match &tokens[token_index] {
                InlineToken::Delimiter(delimiter) => delimiter.marker,
                _ => unreachable!(),
            };
            let can_open = match &tokens[token_index] {
                InlineToken::Delimiter(delimiter) => delimiter.can_open,
                _ => unreachable!(),
            };
            let orig_len = match &tokens[token_index] {
                InlineToken::Delimiter(delimiter) => delimiter.orig_len,
                _ => unreachable!(),
            };
            let slot = marker_slot(marker);
            let bottom = &mut openers_bottom[slot][usize::from(can_open)][orig_len % 3];
            let mut matched_in_search = false;
            let mut depth = stack.len();
            while delimiter_remaining(&tokens[token_index]) > 0 && depth > 0 {
                depth -= 1;
                let entry = &stack[depth];
                if entry.seq <= *bottom {
                    break;
                }
                let opener_index = entry.token as usize;
                let (left, right) = tokens.split_at_mut(token_index);
                let opener = match &mut left[opener_index] {
                    InlineToken::Delimiter(delimiter) => delimiter,
                    _ => continue,
                };
                let closer = match &mut right[0] {
                    InlineToken::Delimiter(delimiter) => delimiter,
                    _ => continue,
                };
                if opener.marker != closer.marker {
                    continue;
                }
                if opener.marker != b'~' && violates_rule_of_three(*opener, *closer) {
                    continue;
                }

                let use_len = if opener.marker == b'~' || (opener.remaining >= 2 && closer.remaining >= 2) {
                    2
                } else {
                    1
                };
                let style = if opener.marker == b'~' {
                    EmphasisStyle::Strike
                } else if use_len == 2 {
                    EmphasisStyle::Bold
                } else {
                    EmphasisStyle::Italic
                };
                let match_index = u32::try_from(matches.len()).expect("match index");
                matches.push(EmphasisMatch {
                    style,
                    next_open: opener.open_head,
                    next_close: None,
                });
                opener.open_head = Some(match_index);
                if let Some(tail) = closer.close_tail {
                    matches[tail as usize].next_close = Some(match_index);
                } else {
                    closer.close_head = Some(match_index);
                }
                closer.close_tail = Some(match_index);
                opener.remaining -= use_len;
                closer.remaining -= use_len;

                let keep = if opener.remaining == 0 { depth } else { depth + 1 };
                stack.truncate(keep);
                depth = stack.len();
                matched_in_search = closer.remaining == 0;
            }
            if !matched_in_search && !stack.is_empty() {
                *bottom = stack.last().expect("non-empty").seq;
            }
        }

        if matches!(
            tokens[token_index],
            InlineToken::Delimiter(d) if d.can_open && d.remaining > 0
        ) {
            stack.push(StackEntry {
                token: u32::try_from(token_index).expect("token index"),
                seq: next_seq,
            });
            next_seq += 1;
        }
    }
}

fn delimiter_remaining(token: &InlineToken<'_>) -> usize {
    match token {
        InlineToken::Delimiter(delimiter) => delimiter.remaining,
        _ => 0,
    }
}

fn marker_slot(marker: u8) -> usize {
    match marker {
        b'*' => 0,
        b'_' => 1,
        _ => 2,
    }
}

fn violates_rule_of_three(opener: Delimiter, closer: Delimiter) -> bool {
    if !opener.can_close && !closer.can_open {
        return false;
    }
    let sum = opener.orig_len + closer.orig_len;
    if !sum.is_multiple_of(3) {
        return false;
    }
    !opener.orig_len.is_multiple_of(3) || !closer.orig_len.is_multiple_of(3)
}

fn emit_tokens(
    text: &str,
    tokens: &[InlineToken<'_>],
    matches: &[EmphasisMatch],
    out: &mut String,
    options: InlineOptions,
    theme: &Theme,
    link_ids: &mut LinkIds,
) {
    let mut depth = [0_usize; 3];
    for token in tokens {
        match token {
            InlineToken::Text(slice) => out.push_str(slice),
            InlineToken::Entity(entity) => {
                out.push_str(std::str::from_utf8(&entity.utf8[..entity.len]).expect("entity utf8"));
            }
            InlineToken::Code(content) => {
                out.push_str(&theme.inline_code_open);
                match code_span_url_end(content) {
                    Some(end) => {
                        let url = &content[..end];
                        let id = link_ids.take();
                        out.push_str("\x1b]8;id=trogonai-");
                        out.push_str(&id.to_string());
                        out.push(';');
                        out.push_str(url);
                        out.push_str("\x1b\\");
                        out.push_str(url);
                        out.push_str("\x1b]8;;\x1b\\");
                        out.push_str(&content[end..]);
                    }
                    None => out.push_str(content),
                }
                out.push_str(theme.inline_code_close());
            }
            InlineToken::Link { link, visible_prefix } => emit_inline_link(
                out,
                *link,
                options.restore_underline_after_link,
                *visible_prefix,
                theme,
                link_ids,
            ),
            InlineToken::Footnote(number) => write_footnote_marker(out, *number),
            InlineToken::Delimiter(delimiter) => {
                let mut close = delimiter.close_head;
                while let Some(index) = close {
                    emit_style(out, matches[index as usize].style, false, &mut depth, options);
                    close = matches[index as usize].next_close;
                }
                out.push_str(&text[delimiter.start..delimiter.start + delimiter.remaining]);
                let mut open = delimiter.open_head;
                while let Some(index) = open {
                    emit_style(out, matches[index as usize].style, true, &mut depth, options);
                    open = matches[index as usize].next_open;
                }
            }
        }
    }
}

fn emit_style(out: &mut String, style: EmphasisStyle, opening: bool, depth: &mut [usize; 3], options: InlineOptions) {
    let slot = match style {
        EmphasisStyle::Bold => 0,
        EmphasisStyle::Italic => 1,
        EmphasisStyle::Strike => 2,
    };
    let (open_seq, close_seq) = match style {
        EmphasisStyle::Bold => (BOLD_OPEN, BOLD_CLOSE),
        EmphasisStyle::Italic => (ITALIC_OPEN, ITALIC_CLOSE),
        EmphasisStyle::Strike => (STRIKE_OPEN, STRIKE_CLOSE),
    };
    let visible = !(style == EmphasisStyle::Bold && options.suppress_bold);
    if opening {
        depth[slot] += 1;
        if visible {
            out.push_str(open_seq);
        }
        return;
    }
    depth[slot] -= 1;
    if !visible {
        return;
    }
    out.push_str(close_seq);
    if depth[slot] > 0 {
        out.push_str(open_seq);
    }
}

fn emit_inline_link(
    out: &mut String,
    link: InlineLink<'_>,
    restore_underline_after_link: bool,
    visible_prefix: Option<&str>,
    theme: &Theme,
    link_ids: &mut LinkIds,
) {
    let id = link_ids.take();
    out.push_str("\x1b]8;id=trogonai-");
    out.push_str(&id.to_string());
    out.push(';');
    out.push_str(link.destination_prefix);
    out.push_str(link.url);
    out.push_str("\x1b\\");
    out.push_str(&theme.link_style);
    out.push_str(UNDERLINE_OPEN);
    if let Some(prefix) = visible_prefix {
        out.push_str(prefix);
    }
    let visible = if link.text.is_empty() && visible_prefix.is_some() {
        "image"
    } else {
        link.text
    };
    match link.label_mode {
        LabelMode::Escaped => out.push_str(&without_punctuation_escapes(visible)),
        LabelMode::Literal => out.push_str(visible),
    }
    out.push_str(UNDERLINE_CLOSE);
    out.push_str(closing_for(&theme.link_style));
    out.push_str("\x1b]8;;\x1b\\");
    if restore_underline_after_link {
        out.push_str(UNDERLINE_OPEN);
    }
}

const MAX_ENTITY_NAME_LEN: usize = 8;

fn decode_entity(text: &str, start: usize) -> Option<DecodedEntity> {
    let bytes = text.as_bytes();
    if start >= bytes.len() || bytes[start] != b'&' {
        return None;
    }
    let window_end = (start + 1 + MAX_ENTITY_NAME_LEN + 1).min(bytes.len());
    let semicolon = bytes[start + 1..window_end]
        .iter()
        .position(|byte| *byte == b';')
        .map(|pos| start + 1 + pos)?;
    let name = &text[start + 1..semicolon];
    if name.is_empty() {
        return None;
    }

    let codepoint = if let Some(decimal_digits) = name.strip_prefix('#') {
        let hex = name.len() > 1 && matches!(name.as_bytes()[1], b'x' | b'X');
        let digits = if hex { &name[2..] } else { decimal_digits };
        if digits.is_empty() {
            return None;
        }
        let value = if hex {
            u32::from_str_radix(digits, 16).ok()?
        } else {
            digits.parse().ok()?
        };
        if value != 0 && (value < 0x20 || (0x7F..=0x9F).contains(&value)) {
            return None;
        }
        if value == 0 || (0xD800..=0xDFFF).contains(&value) {
            0xFFFD
        } else {
            value
        }
    } else {
        const NAMED: [(&str, u32); 13] = [
            ("amp", b'&' as u32),
            ("lt", b'<' as u32),
            ("gt", b'>' as u32),
            ("quot", b'"' as u32),
            ("apos", b'\'' as u32),
            ("nbsp", 0xA0),
            ("copy", 0xA9),
            ("reg", 0xAE),
            ("hellip", 0x2026),
            ("mdash", 0x2014),
            ("ndash", 0x2013),
            ("larr", 0x2190),
            ("rarr", 0x2192),
        ];
        NAMED.iter().find_map(|(entity, cp)| (*entity == name).then_some(*cp))?
    };

    let mut utf8 = [0_u8; 4];
    let len = char::from_u32(codepoint)?.len_utf8();
    char::from_u32(codepoint)?.encode_utf8(&mut utf8[..len]);
    Some(DecodedEntity {
        utf8,
        len,
        end: semicolon + 1,
    })
}

struct CodeSpan {
    content_start: usize,
    content_end: usize,
    end: usize,
}

fn backtick_run_length(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let mut end = start;
    while end < bytes.len() && bytes[end] == b'`' {
        end += 1;
    }
    end - start
}

fn code_span_at(text: &str, start: usize) -> Option<CodeSpan> {
    let run = backtick_run_length(text, start);
    if run == 0 {
        return None;
    }
    let bytes = text.as_bytes();
    let mut index = start + run;
    while index < bytes.len() {
        if bytes[index] != b'`' {
            index += next_character_len(text, index);
            continue;
        }
        let candidate = backtick_run_length(text, index);
        if candidate == run {
            let mut content_start = start + run;
            let mut content_end = index;
            let content = &text[content_start..content_end];
            if content.len() >= 2
                && content.starts_with(' ')
                && content.ends_with(' ')
                && !content.trim_matches(' ').is_empty()
            {
                content_start += 1;
                content_end -= 1;
            }
            return Some(CodeSpan {
                content_start,
                content_end,
                end: index + run,
            });
        }
        index += candidate;
    }
    None
}

/// Whether a link's label is markdown that still holds escapes, or text to
/// write out as it stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LabelMode {
    Escaped,
    Literal,
}

/// Whether a bracketed run with nothing between the brackets is still a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmptyLabel {
    Rejected,
    Allowed,
}

#[derive(Debug, Clone, Copy)]
struct InlineLink<'a> {
    text: &'a str,
    url: &'a str,
    end: usize,
    destination_prefix: &'static str,
    label_mode: LabelMode,
}

impl<'a> InlineLink<'a> {
    const fn plain(text: &'a str, url: &'a str, end: usize) -> Self {
        Self {
            text,
            url,
            end,
            destination_prefix: "",
            label_mode: LabelMode::Escaped,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct FootnoteReference<'a> {
    label: &'a str,
    end: usize,
}

fn write_footnote_marker(out: &mut String, number: FootnoteNumber) {
    write_dim(out, &format!("[{number}]"));
}

fn parse_footnote_reference(text: &str, start: usize, close: usize) -> Option<FootnoteReference<'_>> {
    let bytes = text.as_bytes();
    if start + 4 > bytes.len() || bytes[start] != b'[' || bytes[start + 1] != b'^' {
        return None;
    }
    if close <= start + 2 || close >= bytes.len() || bytes[close] != b']' {
        return None;
    }
    if close + 1 < bytes.len() && bytes[close + 1] == b':' {
        return None;
    }
    Some(FootnoteReference {
        label: &text[start + 2..close],
        end: close + 1,
    })
}

fn parse_bracket_link(text: &str, start: usize) -> Option<InlineLink<'_>> {
    parse_bracket_destination(text, start, EmptyLabel::Rejected)
}

fn parse_image(text: &str, start: usize) -> Option<InlineLink<'_>> {
    let bytes = text.as_bytes();
    if start + 1 >= bytes.len() || bytes[start] != b'!' || bytes[start + 1] != b'[' {
        return None;
    }
    parse_bracket_destination(text, start + 1, EmptyLabel::Allowed)
}

fn parse_bracket_destination(text: &str, start: usize, empty_label: EmptyLabel) -> Option<InlineLink<'_>> {
    let bytes = text.as_bytes();
    if start >= bytes.len() || bytes[start] != b'[' {
        return None;
    }
    let mut label_end = start + 1;
    while label_end < bytes.len() && bytes[label_end] != b']' && bytes[label_end] != b'\n' {
        label_end += 1;
    }
    if label_end >= bytes.len() || bytes[label_end] != b']' {
        return None;
    }
    if empty_label == EmptyLabel::Rejected && label_end == start + 1 {
        return None;
    }
    if label_end + 1 >= bytes.len() || bytes[label_end + 1] != b'(' {
        return None;
    }
    let destination = parse_link_destination(text, label_end + 2)?;
    if !is_valid_link_url(destination.url) {
        return None;
    }
    Some(InlineLink::plain(
        &text[start + 1..label_end],
        destination.url,
        destination.end,
    ))
}

struct LinkDestination<'a> {
    url: &'a str,
    end: usize,
}

fn parse_link_destination(text: &str, start: usize) -> Option<LinkDestination<'_>> {
    let bytes = text.as_bytes();
    let mut index = skip_inline_spaces(text, start);
    if index >= bytes.len() {
        return None;
    }

    let url = if bytes[index] == b'<' {
        let close = bytes[index + 1..]
            .iter()
            .position(|byte| *byte == b'>')
            .map(|pos| index + 1 + pos)?;
        let value = &text[index + 1..close];
        if value.bytes().any(|byte| byte == b'<' || byte == b'\n') {
            return None;
        }
        index = close + 1;
        value
    } else {
        let url_start = index;
        let mut depth = 0_usize;
        while index < bytes.len() {
            let byte = bytes[index];
            if byte == b'\\' && index + 1 < bytes.len() {
                index += 1;
            } else if byte <= b' ' || byte == 0x7f {
                break;
            } else if byte == b'(' {
                depth += 1;
            } else if byte == b')' {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            index += 1;
        }
        if depth != 0 || index == url_start {
            return None;
        }
        &text[url_start..index]
    };

    let after_url = index;
    index = skip_inline_spaces(text, index);
    if index > after_url && index < bytes.len() && bytes[index] != b')' {
        index = link_title_end(text, index)?;
        index = skip_inline_spaces(text, index);
    }
    if index >= bytes.len() || bytes[index] != b')' {
        return None;
    }
    Some(LinkDestination { url, end: index + 1 })
}

fn link_title_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if start >= bytes.len() {
        return None;
    }
    let closer = match bytes[start] {
        b'"' => b'"',
        b'\'' => b'\'',
        b'(' => b')',
        _ => return None,
    };
    let mut index = start + 1;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 1 < bytes.len() {
            index += 2;
            continue;
        }
        if bytes[index] == b'\n' {
            return None;
        }
        if bytes[index] == closer {
            return Some(index + 1);
        }
        index += 1;
    }
    None
}

fn parse_angle_autolink(text: &str, start: usize) -> Option<InlineLink<'_>> {
    let bytes = text.as_bytes();
    if start >= bytes.len() || bytes[start] != b'<' {
        return None;
    }

    let end = angle_autolink_candidate_end(text, start);
    if end <= start + 1 || end > bytes.len() || bytes[end - 1] != b'>' {
        return None;
    }

    let value = &text[start + 1..end - 1];
    if is_angle_autolink_uri(value) && is_valid_link_url(value) {
        return Some(InlineLink {
            text: value,
            url: value,
            end,
            destination_prefix: "",
            label_mode: LabelMode::Literal,
        });
    }
    if is_angle_autolink_email(value) && is_valid_link_url_with_prefix("mailto:", value) {
        return Some(InlineLink {
            text: value,
            url: value,
            end,
            destination_prefix: "mailto:",
            label_mode: LabelMode::Literal,
        });
    }
    None
}

fn angle_autolink_candidate_end(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    if start >= bytes.len() || bytes[start] != b'<' {
        return start;
    }

    let mut end = start + 1;
    while end < bytes.len() && bytes[end] != b'>' && bytes[end] != b'\n' {
        end += 1;
    }
    if end < bytes.len() && bytes[end] == b'>' {
        end + 1
    } else {
        end
    }
}

fn is_angle_autolink_uri(value: &str) -> bool {
    let bytes = value.as_bytes();
    let colon = bytes.iter().position(|byte| *byte == b':').unwrap_or(bytes.len());
    if !(2..=32).contains(&colon) || colon == bytes.len() || !bytes[0].is_ascii_alphabetic() {
        return false;
    }

    bytes[1..colon]
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
        && bytes[colon + 1..]
            .iter()
            .all(|byte| *byte > b' ' && *byte != b'<' && *byte != b'>')
}

fn is_angle_autolink_email(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut at_index = None;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'@' {
            if at_index.is_some() {
                return false;
            }
            at_index = Some(index);
        }
    }

    let Some(at) = at_index else { return false };
    if at == 0 || at + 1 >= bytes.len() {
        return false;
    }
    if !bytes[..at].iter().all(|byte| is_email_local_byte(*byte)) {
        return false;
    }

    let mut label_start = at + 1;
    let mut index = label_start;
    while index <= bytes.len() {
        if index != bytes.len() && bytes[index] != b'.' {
            index += 1;
            continue;
        }
        if !is_email_domain_label(&value[label_start..index]) {
            return false;
        }
        label_start = index + 1;
        index += 1;
    }
    true
}

fn is_email_local_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'.' | b'!'
                | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'/'
                | b'='
                | b'?'
                | b'^'
                | b'_'
                | b'`'
                | b'{'
                | b'|'
                | b'}'
                | b'~'
                | b'-'
        )
}

fn is_email_domain_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    if bytes.is_empty() || bytes.len() > 63 {
        return false;
    }
    bytes.iter().enumerate().all(|(index, byte)| {
        if index == 0 || index + 1 == bytes.len() {
            byte.is_ascii_alphanumeric()
        } else {
            byte.is_ascii_alphanumeric() || *byte == b'-'
        }
    })
}

fn parse_bare_url(text: &str, start: usize, after_opening_delimiter: bool) -> Option<InlineLink<'_>> {
    if !is_bare_url_boundary(text, start, after_opening_delimiter) {
        return None;
    }
    let bytes = text.as_bytes();
    let rest = &bytes[start..];
    let scheme_len = if rest.starts_with(b"https://") {
        "https://".len()
    } else if rest.starts_with(b"http://") {
        "http://".len()
    } else {
        return None;
    };
    let mut end = start + scheme_len;
    while end < bytes.len() && !is_bare_url_terminator(bytes[end]) {
        end += 1;
    }
    while end > start + scheme_len && is_trailing_bare_url_byte(bytes[end - 1]) {
        end -= 1;
    }

    let url = &text[start..end];
    if !is_valid_link_url(url) {
        return None;
    }
    Some(InlineLink::plain(url, url, end))
}

fn malformed_link_candidate_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if start >= bytes.len() || bytes[start] != b'[' {
        return None;
    }

    let mut label_end = start + 1;
    while label_end < bytes.len() && bytes[label_end] != b']' && bytes[label_end] != b'\n' {
        label_end += 1;
    }
    if label_end >= bytes.len() || bytes[label_end] != b']' {
        return None;
    }
    if label_end + 1 >= bytes.len() || bytes[label_end + 1] != b'(' {
        return None;
    }

    let mut candidate_end = label_end + 2;
    while candidate_end < bytes.len() && bytes[candidate_end] != b')' && bytes[candidate_end] != b'\n' {
        candidate_end += 1;
    }
    if candidate_end < bytes.len() && bytes[candidate_end] == b')' {
        return Some(candidate_end + 1);
    }
    Some(candidate_end)
}

/// Where the URL a code span consists of ends, when it is nothing but one.
///
/// Only a sentence-final period is left outside: `_`, `*`, `~`, `!`, `?`, `;`,
/// `:` and `,` can all be URI bytes in literal code.
fn code_span_url_end(content: &str) -> Option<usize> {
    let scheme_len = ["https://", "http://"]
        .iter()
        .find(|scheme| content.starts_with(*scheme))?
        .len();
    let end = if content.len() > scheme_len && content.ends_with('.') {
        content.len() - 1
    } else {
        content.len()
    };
    if end == scheme_len
        || !is_valid_link_url(&content[..end])
        || content.bytes().any(|byte| byte <= b' ' || byte == 0x7f)
    {
        return None;
    }
    Some(end)
}

fn is_valid_link_url(url: &str) -> bool {
    if url.is_empty() || url.len() > MAX_LINK_URL_BYTES {
        return false;
    }
    url.bytes().all(|byte| byte >= 0x20 && byte != 0x7f)
}

fn is_valid_link_url_with_prefix(prefix: &str, url: &str) -> bool {
    if prefix.len() + url.len() > MAX_LINK_URL_BYTES {
        return false;
    }
    prefix.bytes().all(|byte| byte >= 0x20 && byte != 0x7f) && is_valid_link_url(url)
}

fn is_bare_url_boundary(text: &str, start: usize, after_opening_delimiter: bool) -> bool {
    if start == 0 || after_opening_delimiter {
        return true;
    }
    let previous = text.as_bytes()[start - 1];
    !is_word_byte(previous) && previous != b'<'
}

fn is_bare_url_terminator(byte: u8) -> bool {
    ascii::is_whitespace(byte) || matches!(byte, b')' | b']' | b'}' | b'>')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Numbering {
        labels: Vec<String>,
    }

    impl FootnoteSink for Numbering {
        fn register(&mut self, label: &str) -> Result<FootnoteNumber, SinkFailure> {
            if let Some(position) = self.labels.iter().position(|known| known == label) {
                return Ok(FootnoteNumber::new(position + 1));
            }
            self.labels.push(label.to_owned());
            Ok(FootnoteNumber::new(self.labels.len()))
        }
    }

    struct Deaf;

    impl FootnoteSink for Deaf {
        fn register(&mut self, _label: &str) -> Result<FootnoteNumber, SinkFailure> {
            Err(SinkFailure("no footnotes here".into()))
        }
    }

    fn render(text: &str) -> String {
        let mut ids = LinkIds::new();
        let mut out = String::new();
        Inline::new(Theme::trogonai_dark(), &mut ids)
            .write(text, &mut out)
            .expect("no sink to refuse");
        out
    }

    fn render_without_bold(text: &str) -> String {
        let mut ids = LinkIds::new();
        let mut out = String::new();
        Inline::new(Theme::trogonai_dark(), &mut ids)
            .write_without_bold(text, &mut out)
            .expect("no sink to refuse");
        out
    }

    fn link(id: u32, url: &str, label: &str) -> String {
        format!(
            "\x1b]8;id=trogonai-{id};{url}\x1b\\{LINK_OPEN}{UNDERLINE_OPEN}{label}{UNDERLINE_CLOSE}\x1b[39m\x1b]8;;\x1b\\"
        )
    }

    const LINK_OPEN: &str = "\x1b[38;5;75m";

    fn code(body: &str) -> String {
        let theme = Theme::trogonai_dark();
        format!("{}{body}{}", theme.inline_code_open, theme.inline_code_close())
    }

    fn code_link(id: u32, url: &str, after: &str) -> String {
        code(&format!(
            "\x1b]8;id=trogonai-{id};{url}\x1b\\{url}\x1b]8;;\x1b\\{after}"
        ))
    }

    #[test]
    fn standalone_url_in_code_is_linked_while_excluded_boundaries_stay_literal() {
        assert_eq!(
            render("`https://code.example` wordhttps://word.example <<https://angle.example>>"),
            format!(
                "{} wordhttps://word.example <<https://angle.example>>",
                code_link(0, "https://code.example", "")
            )
        );
    }

    #[test]
    fn inline_code_urls_keep_literal_bytes_and_trailing_punctuation_outside_links() {
        assert_eq!(
            render("See `https://example.com/path_~*.` and `https://example.com/a\\_b`."),
            format!(
                "See {} and {}.",
                code_link(0, "https://example.com/path_~*", "."),
                code_link(1, "https://example.com/a\\_b", "")
            )
        );
    }

    #[test]
    fn inline_code_urls_preserve_literal_trailing_uri_punctuation() {
        for url in [
            "https://example.com/a!",
            "https://example.com/a?",
            "https://example.com/a;",
            "https://example.com/a:",
            "https://example.com/a,",
        ] {
            assert_eq!(
                render(&format!("Open `{url}`")),
                format!("Open {}", code_link(0, url, ""))
            );
        }
    }

    #[test]
    fn non_url_and_unsafe_inline_code_stays_literal() {
        let oversized = format!("`https://{}`", "a".repeat(MAX_LINK_URL_BYTES + 1));
        for input in [
            "`not a URL`",
            "`curl https://example.com`",
            "`https://example.com more`",
            "`http://`",
            "`https://example.com\x07`",
            "`<https://example.com>`",
            oversized.as_str(),
        ] {
            assert!(!render(input).contains("\x1b]8;"), "{input:?}");
        }
    }

    #[test]
    fn text_with_no_markers_passes_through() {
        assert_eq!(render("plain text"), "plain text");
        assert_eq!(render("\u{4e2d}\u{6587} \u{1f600}"), "\u{4e2d}\u{6587} \u{1f600}");
    }

    #[test]
    fn the_three_paired_markers_open_and_close() {
        assert_eq!(
            render("**b** *i* ~~s~~"),
            format!("{BOLD_OPEN}b{BOLD_CLOSE} {ITALIC_OPEN}i{ITALIC_CLOSE} {STRIKE_OPEN}s{STRIKE_CLOSE}")
        );
    }

    #[test]
    fn unmatched_markers_stay_literal_and_unclosed_code_spans_do_not_open() {
        assert_eq!(render("unclosed **bold"), "unclosed **bold");
        assert_eq!(render("unclosed `code"), "unclosed `code");
    }

    #[test]
    fn markers_inside_a_code_span_are_the_characters_they_are() {
        assert_eq!(
            render("`**a**`"),
            format!(
                "{}**a**{}",
                Theme::trogonai_dark().inline_code_open,
                Theme::trogonai_dark().inline_code_close()
            )
        );
    }

    #[test]
    fn a_light_terminal_gets_the_other_grey() {
        let mut ids = LinkIds::new();
        let mut out = String::new();
        Inline::new(Theme::trogonai_light(), &mut ids)
            .write("`a`", &mut out)
            .expect("no sink to refuse");
        assert_eq!(
            out,
            format!(
                "{}a{}",
                Theme::trogonai_light().inline_code_open,
                Theme::trogonai_light().inline_code_close()
            )
        );
    }

    #[test]
    fn underscores_inside_a_word_are_left_alone() {
        assert_eq!(render("snake_case_name"), "snake_case_name");
        assert_eq!(render("a__b__c"), "a__b__c");
    }

    #[test]
    fn a_marker_with_space_behind_it_is_a_character() {
        assert_eq!(render("* not italic *"), "* not italic *");
        assert_eq!(render("~~ no strike ~~"), "~~ no strike ~~");
    }

    #[test]
    fn closing_one_kind_of_bold_leaves_the_other_kind_open() {
        assert_eq!(
            render("__a **b** c__"),
            format!("{BOLD_OPEN}a {BOLD_OPEN}b{BOLD_CLOSE}{BOLD_OPEN} c{BOLD_CLOSE}")
        );
    }

    #[test]
    fn every_link_gets_its_own_identifier() {
        assert_eq!(
            render("[x](https://a.example) [y](https://b.example)"),
            format!(
                "{} {}",
                link(0, "https://a.example", "x"),
                link(1, "https://b.example", "y")
            )
        );
    }

    #[test]
    fn identifiers_carry_across_the_lines_of_one_rendering() {
        let mut ids = LinkIds::new();
        let mut out = String::new();
        for _ in 0..2 {
            Inline::new(Theme::trogonai_dark(), &mut ids)
                .write("[x](https://a.example)", &mut out)
                .expect("no sink to refuse");
        }
        assert_eq!(
            out,
            format!(
                "{}{}",
                link(0, "https://a.example", "x"),
                link(1, "https://a.example", "x")
            )
        );
    }

    #[test]
    fn an_image_is_marked_and_named_even_with_nothing_to_name_it() {
        assert_eq!(
            render("![alt](https://a.example/i.png)"),
            link(0, "https://a.example/i.png", "\u{25a7} alt")
        );
        assert_eq!(
            render("![](https://a.example/i.png)"),
            link(0, "https://a.example/i.png", "\u{25a7} image")
        );
    }

    #[test]
    fn a_destination_holding_a_control_byte_is_not_a_link() {
        assert_eq!(
            render("[a](https://a.example/\x1b]8;;x)"),
            "[a](https://a.example/\x1b]8;;x)"
        );
    }

    #[test]
    fn a_bracket_run_that_failed_to_be_a_link_is_not_offered_to_the_next_parser() {
        assert_eq!(render("\\[a](https://a.example)"), "[a](https://a.example)");
    }

    #[test]
    fn an_angle_autolink_shows_the_destination_it_points_at() {
        assert_eq!(
            render("<https://a.example>"),
            link(0, "https://a.example", "https://a.example")
        );
        assert_eq!(render("<not a url>"), "<not a url>");
    }

    #[test]
    fn an_address_in_angles_gets_the_scheme_it_was_missing() {
        assert_eq!(
            render("<who@a.example>"),
            format!(
                "\x1b]8;id=trogonai-0;mailto:who@a.example\x1b\\{LINK_OPEN}{UNDERLINE_OPEN}who@a.example{UNDERLINE_CLOSE}\x1b[39m\x1b]8;;\x1b\\"
            )
        );
        assert_eq!(render("<who@-a.example>"), "<who@-a.example>");
    }

    #[test]
    fn a_bare_url_stops_before_the_punctuation_that_ended_the_sentence() {
        assert_eq!(
            render("see https://a.example/x. done"),
            format!("see {}. done", link(0, "https://a.example/x", "https://a.example/x"))
        );
    }

    #[test]
    fn a_bare_url_inside_emphasis_stops_where_the_emphasis_closes() {
        assert_eq!(
            render("_https://a.example_"),
            format!(
                "{ITALIC_OPEN}{}{ITALIC_CLOSE}",
                link(0, "https://a.example", "https://a.example")
            )
        );
    }

    #[test]
    fn a_footnote_reference_becomes_a_number_and_the_same_label_the_same_number() {
        let mut numbering = Numbering::default();
        let mut ids = LinkIds::new();
        let mut out = String::new();
        let mut inline = Inline::new(Theme::trogonai_dark(), &mut ids);
        inline.footnotes = Some(&mut numbering);
        inline
            .write("a[^one] b[^two] c[^one]", &mut out)
            .expect("the sink numbers");

        let mut marker = String::new();
        write_dim(&mut marker, "[1]");
        let mut second = String::new();
        write_dim(&mut second, "[2]");
        assert_eq!(out, format!("a{marker} b{second} c{marker}"));
    }

    #[test]
    fn without_a_sink_a_footnote_reference_is_the_text_it_is() {
        assert_eq!(render("a[^one]"), "a[^one]");
    }

    #[test]
    fn a_definition_is_not_a_reference_to_itself() {
        let mut numbering = Numbering::default();
        let mut ids = LinkIds::new();
        let mut out = String::new();
        let mut inline = Inline::new(Theme::trogonai_dark(), &mut ids);
        inline.footnotes = Some(&mut numbering);
        inline.write("[^one]: body", &mut out).expect("no reference");

        assert_eq!(out, "[^one]: body");
        assert!(numbering.labels.is_empty());
    }

    #[test]
    fn a_sink_that_refuses_stops_the_line() {
        let mut deaf = Deaf;
        let mut ids = LinkIds::new();
        let mut out = String::new();
        let mut inline = Inline::new(Theme::trogonai_dark(), &mut ids);
        inline.footnotes = Some(&mut deaf);
        let refusal = inline.write("a[^one] b", &mut out).expect_err("refused");

        assert_eq!(refusal.to_string(), "no footnotes here");
        assert_eq!(out, "");
    }

    #[test]
    fn a_line_already_bold_has_its_bold_markers_taken_out() {
        assert_eq!(render_without_bold("**a** and __b__ and *c*"), {
            format!("a and b and {ITALIC_OPEN}c{ITALIC_CLOSE}")
        });
    }

    #[test]
    fn stripping_bold_leaves_a_code_span_as_it_was() {
        assert_eq!(
            render_without_bold("`**a**`"),
            format!(
                "{}**a**{}",
                Theme::trogonai_dark().inline_code_open,
                Theme::trogonai_dark().inline_code_close()
            )
        );
    }

    #[test]
    fn an_underlined_line_gets_its_underline_back_after_a_link() {
        let mut ids = LinkIds::new();
        let mut out = String::new();
        let mut inline = Inline::new(Theme::trogonai_dark(), &mut ids);
        inline.underline = SurroundingUnderline::Present;
        inline
            .write("[x](https://a.example)", &mut out)
            .expect("no sink to refuse");

        assert_eq!(out, format!("{}{UNDERLINE_OPEN}", link(0, "https://a.example", "x")));
    }

    #[test]
    fn a_label_keeps_what_its_backslashes_were_protecting() {
        assert_eq!(
            render("[a\\*b](https://a.example)"),
            link(0, "https://a.example", "a*b")
        );
    }

    #[test]
    fn identifiers_wrap_rather_than_running_out() {
        let mut ids = LinkIds(u32::MAX);
        assert_eq!(ids.take(), u32::MAX);
        assert_eq!(ids.take(), 0);
    }
}
