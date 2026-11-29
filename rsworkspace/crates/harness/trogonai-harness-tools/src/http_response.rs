//! What a server said, before anybody believes it.
//!
//! Bytes rather than text throughout. A field value is allowed to carry bytes
//! above ASCII and a status line's reason phrase is allowed to carry anything
//! printable, so decoding here would reject responses the grammar permits.
//! Whoever needs one of these values as text decodes it where it is used.

use thiserror::Error;
use trogonai_harness_types::HttpStatus;

mod constants;
pub use constants::{MAX_BODY_BYTES, MAX_HEADER_BYTES};

/// Why a response was not believed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ResponseError {
    /// The response does not parse as HTTP/1.x.
    #[error("the response is not valid HTTP")]
    InvalidHttpResponse,
    /// The response says where its body ends in two ways that disagree.
    #[error("the response frames its body two ways")]
    AmbiguousHttpFraming,
    /// The response is chunked in a way the runtime does not decode.
    #[error("the response uses an unsupported transfer encoding")]
    UnsupportedTransferEncoding,
    /// The body is past the ceiling the caller set.
    #[error("the response body is too large")]
    BodyTooLarge,
}

/// The version a response announced itself as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpVersion {
    /// `HTTP/1.0`, which has no chunked transfer coding.
    Http10,
    /// `HTTP/1.1`.
    Http11,
}

/// How a reader knows where the body ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyFraming {
    /// The status says there is no body, whatever the fields claim.
    NoBody,
    /// The body is exactly this many bytes.
    ContentLength(usize),
    /// The body arrives in chunks that announce their own sizes.
    Chunked,
    /// The body ends when the connection does.
    CloseDelimited,
}

/// The first line of a response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusLine {
    /// What it says it speaks.
    pub version: HttpVersion,
    /// What it answered with.
    pub status: HttpStatus,
}

/// One header field, with its obs-folds already joined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldLine {
    name: String,
    value: Vec<u8>,
}

impl FieldLine {
    /// The field's name, which the grammar guarantees is ASCII.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// What it says, as it stands.
    #[must_use]
    pub fn value(&self) -> &[u8] {
        &self.value
    }

    /// Whether this is the field called `name`, which HTTP spells case-blind.
    #[must_use]
    pub fn is(&self, name: &str) -> bool {
        self.name.eq_ignore_ascii_case(name)
    }
}

/// A response head the runtime is willing to act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHead {
    /// What the response says it speaks.
    pub version: HttpVersion,
    /// What it answered with.
    pub status: HttpStatus,
    /// Where its body ends.
    pub framing: BodyFraming,
    /// Where it wants to send the request instead.
    pub location: Option<Vec<u8>>,
    /// The first content coding it named.
    pub content_encoding: Option<Vec<u8>>,
    /// How many times it named one, which more than once makes unreadable.
    pub content_encoding_count: usize,
    /// What it says the body is.
    pub content_type: Option<Vec<u8>>,
}

/// The head of a response, given the bytes before its blank line.
///
/// # Errors
///
/// Returns [`ResponseError`] when the head does not parse, when it frames its
/// body two ways, or when it is chunked in a way the runtime does not decode.
pub fn parse_head(header: &[u8]) -> Result<ParsedHead, ResponseError> {
    let status_end = find_slice(header, b"\r\n");
    let status_line = status_end.map_or(header, |end| &header[..end]);
    let fields = status_end.map_or(&b""[..], |end| &header[end + 2..]);
    let status = parse_status_line(status_line)?;

    let mut parsed = ParsedHead {
        version: status.version,
        status: status.status,
        framing: BodyFraming::CloseDelimited,
        location: None,
        content_encoding: None,
        content_encoding_count: 0,
        content_type: None,
    };

    let mut framing = ResponseFramingState::default();
    for field in FieldLines::over(fields) {
        apply_head_field(&mut parsed, &mut framing, &field?);
    }
    parsed.framing = response_body_framing(status, &framing)?;
    Ok(parsed)
}

fn apply_head_field(parsed: &mut ParsedHead, framing: &mut ResponseFramingState, field: &FieldLine) {
    if field.is("Location") {
        parsed.location = Some(field.value().to_vec());
    } else if field.is("Content-Encoding") {
        if parsed.content_encoding.is_none() {
            parsed.content_encoding = Some(field.value().to_vec());
        }
        parsed.content_encoding_count += 1;
    } else if field.is("Content-Type") {
        parsed.content_type = Some(field.value().to_vec());
    } else if field.is("Content-Length") {
        framing.content_length_present = true;
        framing.content_length_error =
            framing
                .content_length_error
                .or(parse_content_length_value(field.value(), &mut framing.content_length).err());
    } else if field.is("Transfer-Encoding") {
        framing.transfer_coding.present = true;
        framing.transfer_coding_error = framing.transfer_coding_error.or(parse_transfer_encoding_value(
            field.value(),
            &mut framing.transfer_coding,
        )
        .err());
    }
}

#[derive(Debug, Default)]
struct TransferCodingState {
    present: bool,
    count: usize,
    sole_is_chunked: bool,
}

#[derive(Debug, Default)]
struct ResponseFramingState {
    content_length: Option<usize>,
    content_length_present: bool,
    content_length_error: Option<ResponseError>,
    transfer_coding: TransferCodingState,
    transfer_coding_error: Option<ResponseError>,
}

#[derive(Debug)]
struct TransferCoding<'a> {
    name: &'a [u8],
    has_parameters: bool,
}

fn response_body_framing(status: StatusLine, framing: &ResponseFramingState) -> Result<BodyFraming, ResponseError> {
    if let Some(error) = framing.content_length_error.or(framing.transfer_coding_error) {
        return Err(error);
    }

    let transfer_coding = &framing.transfer_coding;
    if transfer_coding.present && transfer_coding.count == 0 {
        return Err(ResponseError::InvalidHttpResponse);
    }
    if status.version == HttpVersion::Http10 && transfer_coding.present {
        return Err(ResponseError::InvalidHttpResponse);
    }

    let code = status.status.code();
    if code == 204 || code == 304 {
        return Ok(BodyFraming::NoBody);
    }
    if transfer_coding.present {
        if framing.content_length_present {
            return Err(ResponseError::AmbiguousHttpFraming);
        }
        if transfer_coding.count == 1 && transfer_coding.sole_is_chunked {
            return Ok(BodyFraming::Chunked);
        }
        return Err(ResponseError::UnsupportedTransferEncoding);
    }
    Ok(framing
        .content_length
        .map_or(BodyFraming::CloseDelimited, BodyFraming::ContentLength))
}

/// The status line of a response.
///
/// # Errors
///
/// Returns [`ResponseError::InvalidHttpResponse`] unless the line is exactly a
/// known version, one space, three digits naming a real status, one space, and a
/// reason phrase of printable bytes.
pub fn parse_status_line(line: &[u8]) -> Result<StatusLine, ResponseError> {
    if line.len() < 13 {
        return Err(ResponseError::InvalidHttpResponse);
    }
    let version = match &line[..8] {
        b"HTTP/1.0" => HttpVersion::Http10,
        b"HTTP/1.1" => HttpVersion::Http11,
        _ => return Err(ResponseError::InvalidHttpResponse),
    };
    if line[8] != b' ' || line[12] != b' ' {
        return Err(ResponseError::InvalidHttpResponse);
    }
    if !line[9..12].iter().all(u8::is_ascii_digit) {
        return Err(ResponseError::InvalidHttpResponse);
    }
    let digits = core::str::from_utf8(&line[9..12]).map_err(|_| ResponseError::InvalidHttpResponse)?;
    let code: u16 = digits.parse().map_err(|_| ResponseError::InvalidHttpResponse)?;
    if !(100..=599).contains(&code) {
        return Err(ResponseError::InvalidHttpResponse);
    }
    if !line[13..].iter().all(|byte| is_reason_byte(*byte)) {
        return Err(ResponseError::InvalidHttpResponse);
    }
    Ok(StatusLine {
        version,
        status: HttpStatus::new(code),
    })
}

fn is_reason_byte(byte: u8) -> bool {
    matches!(byte, b'\t' | b' ' | 0x21..=0x7e) || byte >= 0x80
}

/// The header fields of a response, one joined field at a time.
///
/// An obs-fold is a continuation line, which the grammar deprecates and some
/// intermediaries still send. It is joined here into the field it continues, with
/// a single space in place of the break, so that no later reader has to know a
/// field can arrive in pieces.
#[derive(Debug)]
pub struct FieldLines<'a> {
    raw: &'a [u8],
    cursor: usize,
}

impl<'a> FieldLines<'a> {
    /// Reads the fields out of the bytes after a status line.
    #[must_use]
    pub const fn over(raw: &'a [u8]) -> Self {
        Self { raw, cursor: 0 }
    }

    fn next_raw_line(&mut self) -> Option<&'a [u8]> {
        if self.cursor >= self.raw.len() {
            return None;
        }
        let remaining = &self.raw[self.cursor..];
        match find_slice(remaining, b"\r\n") {
            Some(line_end) => {
                self.cursor += line_end + 2;
                Some(&remaining[..line_end])
            }
            None => {
                self.cursor = self.raw.len();
                Some(remaining)
            }
        }
    }

    fn stop(&mut self) -> ResponseError {
        self.cursor = self.raw.len();
        ResponseError::InvalidHttpResponse
    }
}

impl Iterator for FieldLines<'_> {
    type Item = Result<FieldLine, ResponseError>;

    fn next(&mut self) -> Option<Self::Item> {
        let first = self.next_raw_line()?;
        if first.first().is_none_or(|byte| matches!(byte, b' ' | b'\t')) {
            return Some(Err(self.stop()));
        }

        let mut joined = first.to_vec();
        while self.cursor < self.raw.len() {
            let saved_cursor = self.cursor;
            let Some(continuation) = self.next_raw_line() else {
                break;
            };
            if !continuation.first().is_some_and(|byte| matches!(byte, b' ' | b'\t')) {
                self.cursor = saved_cursor;
                break;
            }
            joined.push(b' ');
            joined.extend_from_slice(trim_start_ows(continuation));
        }

        let parsed = parse_field_line(&joined);
        if parsed.is_err() {
            self.cursor = self.raw.len();
        }
        Some(parsed)
    }
}

/// One header field, given the whole line.
///
/// # Errors
///
/// Returns [`ResponseError::InvalidHttpResponse`] when the name is not a token,
/// when there is no colon, or when the value carries a control byte.
pub fn parse_field_line(line: &[u8]) -> Result<FieldLine, ResponseError> {
    if line.first().is_none_or(|byte| matches!(byte, b' ' | b'\t')) {
        return Err(ResponseError::InvalidHttpResponse);
    }
    let colon = find_byte(line, b':').ok_or(ResponseError::InvalidHttpResponse)?;
    let name = &line[..colon];
    if name.is_empty() || !name.iter().all(|byte| is_tchar(*byte)) {
        return Err(ResponseError::InvalidHttpResponse);
    }

    let value = trim_ows(&line[colon + 1..]);
    if !value.iter().all(|byte| matches!(byte, b'\t' | b' ') || *byte >= 0x21) {
        return Err(ResponseError::InvalidHttpResponse);
    }
    if value.contains(&0x7f) {
        return Err(ResponseError::InvalidHttpResponse);
    }
    Ok(FieldLine {
        name: String::from_utf8(name.to_vec()).map_err(|_| ResponseError::InvalidHttpResponse)?,
        value: value.to_vec(),
    })
}

fn parse_content_length_value(value: &[u8], expected: &mut Option<usize>) -> Result<(), ResponseError> {
    for raw_member in value.split(|byte| *byte == b',') {
        let member = trim_ows(raw_member);
        if member.is_empty() || !member.iter().all(u8::is_ascii_digit) {
            return Err(ResponseError::InvalidHttpResponse);
        }
        let text = core::str::from_utf8(member).map_err(|_| ResponseError::InvalidHttpResponse)?;
        let length: usize = text.parse().map_err(|_| ResponseError::InvalidHttpResponse)?;
        match *expected {
            Some(prior) if prior != length => return Err(ResponseError::AmbiguousHttpFraming),
            Some(_) => {}
            None => *expected = Some(length),
        }
    }
    Ok(())
}

fn parse_transfer_encoding_value(value: &[u8], state: &mut TransferCodingState) -> Result<(), ResponseError> {
    let mut member_start = 0;
    let mut in_quote = false;
    let mut escaped = false;

    let mut index = 0;
    while index <= value.len() {
        let at_end = index == value.len();
        let byte = if at_end { 0 } else { value[index] };
        if !at_end && in_quote {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_quote = false;
            }
            index += 1;
            continue;
        }
        if !at_end && byte == b'"' {
            in_quote = true;
            index += 1;
            continue;
        }
        if !at_end && byte != b',' {
            index += 1;
            continue;
        }
        if in_quote || escaped {
            return Err(ResponseError::InvalidHttpResponse);
        }

        let member = trim_ows(&value[member_start..index]);
        member_start = index + 1;
        index += 1;
        if member.is_empty() {
            continue;
        }

        let coding = parse_transfer_coding_member(member)?;
        let is_chunked = coding.name.eq_ignore_ascii_case(b"chunked");
        if is_chunked && coding.has_parameters {
            return Err(ResponseError::InvalidHttpResponse);
        }
        state.count += 1;
        state.sole_is_chunked = state.count == 1 && is_chunked;
    }
    Ok(())
}

fn parse_transfer_coding_member(member: &[u8]) -> Result<TransferCoding<'_>, ResponseError> {
    let mut index = 0;
    let name = consume_token(member, &mut index).ok_or(ResponseError::InvalidHttpResponse)?;
    let mut has_parameters = false;
    while index < member.len() {
        skip_ows(member, &mut index);
        if member.get(index) != Some(&b';') {
            return Err(ResponseError::InvalidHttpResponse);
        }
        index += 1;
        skip_ows(member, &mut index);
        consume_token(member, &mut index).ok_or(ResponseError::InvalidHttpResponse)?;
        skip_ows(member, &mut index);
        if member.get(index) != Some(&b'=') {
            return Err(ResponseError::InvalidHttpResponse);
        }
        index += 1;
        skip_ows(member, &mut index);
        match member.get(index) {
            None => return Err(ResponseError::InvalidHttpResponse),
            Some(b'"') => consume_quoted_string(member, &mut index)?,
            Some(_) => {
                consume_token(member, &mut index).ok_or(ResponseError::InvalidHttpResponse)?;
            }
        }
        has_parameters = true;
    }
    Ok(TransferCoding { name, has_parameters })
}

/// The size a chunk announces, given its size line.
///
/// # Errors
///
/// Returns [`ResponseError::InvalidHttpResponse`] when the line does not start
/// with hexadecimal digits or when what follows them is not chunk extensions.
pub fn parse_chunk_size_line(line: &[u8]) -> Result<usize, ResponseError> {
    let mut index = 0;
    while index < line.len() && line[index].is_ascii_hexdigit() {
        index += 1;
    }
    if index == 0 {
        return Err(ResponseError::InvalidHttpResponse);
    }
    let digits = core::str::from_utf8(&line[..index]).map_err(|_| ResponseError::InvalidHttpResponse)?;
    let chunk_len = usize::from_str_radix(digits, 16).map_err(|_| ResponseError::InvalidHttpResponse)?;
    parse_chunk_extensions(line, &mut index)?;
    Ok(chunk_len)
}

fn parse_chunk_extensions(line: &[u8], index: &mut usize) -> Result<(), ResponseError> {
    while *index < line.len() {
        let bws_start = *index;
        skip_ows(line, index);
        if *index == line.len() {
            if *index != bws_start {
                return Err(ResponseError::InvalidHttpResponse);
            }
            return Ok(());
        }
        if line[*index] != b';' {
            return Err(ResponseError::InvalidHttpResponse);
        }
        *index += 1;
        skip_ows(line, index);
        consume_token(line, index).ok_or(ResponseError::InvalidHttpResponse)?;

        let before_optional_value_bws = *index;
        skip_ows(line, index);
        if line.get(*index) == Some(&b'=') {
            *index += 1;
            skip_ows(line, index);
            match line.get(*index) {
                None => return Err(ResponseError::InvalidHttpResponse),
                Some(b'"') => consume_quoted_string(line, index)?,
                Some(_) => {
                    consume_token(line, index).ok_or(ResponseError::InvalidHttpResponse)?;
                }
            }
        } else if *index == line.len() && *index != before_optional_value_bws {
            return Err(ResponseError::InvalidHttpResponse);
        }
    }
    Ok(())
}

/// Adds `bytes` to `body` unless that would put it over `cap`.
///
/// # Errors
///
/// Returns [`ResponseError::BodyTooLarge`] rather than a truncated body, because
/// a partial document read as a whole one answers the wrong question.
pub fn append_capped(body: &mut Vec<u8>, bytes: &[u8], cap: usize) -> Result<(), ResponseError> {
    if bytes.len() > cap.saturating_sub(body.len()) {
        return Err(ResponseError::BodyTooLarge);
    }
    body.extend_from_slice(bytes);
    Ok(())
}

fn consume_token<'a>(bytes: &'a [u8], index: &mut usize) -> Option<&'a [u8]> {
    let start = *index;
    while *index < bytes.len() && is_tchar(bytes[*index]) {
        *index += 1;
    }
    if *index == start {
        return None;
    }
    Some(&bytes[start..*index])
}

fn skip_ows(bytes: &[u8], index: &mut usize) {
    while *index < bytes.len() && matches!(bytes[*index], b' ' | b'\t') {
        *index += 1;
    }
}

fn consume_quoted_string(bytes: &[u8], index: &mut usize) -> Result<(), ResponseError> {
    if bytes.get(*index) != Some(&b'"') {
        return Err(ResponseError::InvalidHttpResponse);
    }
    *index += 1;
    while *index < bytes.len() {
        let byte = bytes[*index];
        if byte == b'"' {
            *index += 1;
            return Ok(());
        }
        if byte == b'\\' {
            *index += 1;
            if !bytes.get(*index).copied().is_some_and(is_quoted_pair_byte) {
                return Err(ResponseError::InvalidHttpResponse);
            }
            *index += 1;
            continue;
        }
        if !is_quoted_text_byte(byte) {
            return Err(ResponseError::InvalidHttpResponse);
        }
        *index += 1;
    }
    Err(ResponseError::InvalidHttpResponse)
}

fn is_tchar(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~'
        )
}

fn is_quoted_text_byte(byte: u8) -> bool {
    matches!(byte, b'\t' | b' ' | 0x21 | 0x23..=0x5b | 0x5d..=0x7e) || byte >= 0x80
}

fn is_quoted_pair_byte(byte: u8) -> bool {
    matches!(byte, b'\t' | b' ' | 0x21..=0x7e) || byte >= 0x80
}

fn trim_ows(bytes: &[u8]) -> &[u8] {
    trim_start_ows(trim_end_ows(bytes))
}

fn trim_start_ows(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|byte| !matches!(byte, b' ' | b'\t'))
        .unwrap_or(bytes.len());
    &bytes[start..]
}

fn trim_end_ows(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .rposition(|byte| !matches!(byte, b' ' | b'\t'))
        .map_or(0, |at| at + 1);
    &bytes[..end]
}

fn find_byte(haystack: &[u8], needle: u8) -> Option<usize> {
    haystack.iter().position(|byte| *byte == needle)
}

fn find_slice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

#[cfg(test)]
mod tests;
