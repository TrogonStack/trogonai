//! Strict finite HTTP/1.1 request framing for the relay ingress.
//!
//! A pre-decoded HTTP request cannot prove the wire framing properties the
//! finite profile requires. This module keeps that proof in a typed seam:
//! [`FiniteHttp1Parser`] consumes the exact request-head bytes and the exact
//! transfer-coded body bytes, and only it can produce a
//! [`ParsedIngressRequest`] for the ingress adapter.

use super::super::http_admission::StreamSender;
use super::super::http_transport::{is_field_name, is_valid_field_value};
use super::{IngressError, IngressLimits, TrustedHttpsEndpoint};

/// The body framing declared by a parsed request head.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BodyFraming {
    /// No Content-Length and no Transfer-Encoding.
    Empty,
    /// An exact Content-Length body.
    ContentLength(usize),
    /// HTTP/1.1 chunked transfer coding.
    Chunked,
}

/// The exact bytes of one request, before any HTTP decoding.
///
/// `head` includes the request line, header section and the terminating empty
/// line. `body` is the transfer-coded body exactly as received, with no bytes
/// from a following message.
#[derive(Clone, Copy, Debug)]
pub struct RawHttpRequest<'a> {
    head: &'a [u8],
    body: &'a [u8],
}

impl<'a> RawHttpRequest<'a> {
    #[must_use]
    pub const fn new(head: &'a [u8], body: &'a [u8]) -> Self {
        Self { head, body }
    }

    #[must_use]
    pub const fn head(&self) -> &'a [u8] {
        self.head
    }

    #[must_use]
    pub const fn body(&self) -> &'a [u8] {
        self.body
    }
}

/// A parsed request head whose body framing has been proven.
#[derive(Clone, Debug)]
pub struct ParsedHead {
    method: String,
    target_uri: String,
    headers: Vec<(String, String)>,
    framing: BodyFraming,
    max_request_content: usize,
    header_section_bytes: usize,
}

impl ParsedHead {
    #[must_use]
    pub fn method(&self) -> &str {
        &self.method
    }

    #[must_use]
    pub fn target_uri(&self) -> &str {
        &self.target_uri
    }

    #[must_use]
    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    #[must_use]
    pub const fn body_framing(&self) -> BodyFraming {
        self.framing
    }

    #[must_use]
    pub const fn header_section_bytes(&self) -> usize {
        self.header_section_bytes
    }

    /// Joins the proven head to the exact transfer-coded body bytes.
    pub fn finish(self, raw_body: &[u8]) -> Result<ParsedIngressRequest, IngressError> {
        let body = match self.framing {
            BodyFraming::Empty => {
                if !raw_body.is_empty() {
                    return Err(IngressError::TrailingBytes);
                }
                Vec::new()
            }
            BodyFraming::ContentLength(length) => {
                if raw_body.len() != length {
                    return Err(IngressError::BodyFraming);
                }
                raw_body.to_vec()
            }
            BodyFraming::Chunked => decode_chunked(raw_body, self.max_request_content)?,
        };
        if matches!(self.method.as_str(), "GET" | "HEAD") && !body.is_empty() {
            return Err(IngressError::BodyNotAllowed);
        }
        Ok(ParsedIngressRequest {
            stream: None,
            method: self.method,
            target_uri: self.target_uri,
            headers: self.headers,
            body,
            header_section_bytes: self.header_section_bytes,
        })
    }
}

/// A request whose trusted origin, header bounds and exact finite framing
/// have all been proven by [`FiniteHttp1Parser`].
#[derive(Clone, Debug)]
pub struct ParsedIngressRequest {
    stream: Option<StreamSender>,
    method: String,
    target_uri: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    header_section_bytes: usize,
}

impl ParsedIngressRequest {
    pub(crate) fn with_stream_sender(mut self, sender: StreamSender) -> Self {
        self.stream = Some(sender);
        self
    }

    #[must_use]
    pub fn method(&self) -> &str {
        &self.method
    }

    #[must_use]
    pub fn target_uri(&self) -> &str {
        &self.target_uri
    }

    #[must_use]
    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }

    #[must_use]
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    #[must_use]
    pub const fn header_section_bytes(&self) -> usize {
        self.header_section_bytes
    }

    #[must_use]
    pub fn as_admission_request(&self) -> super::super::http_admission::HttpAdmissionRequest<'_> {
        let request = super::super::http_admission::HttpAdmissionRequest::new(
            &self.method,
            &self.target_uri,
            &self.headers,
            &self.body,
        );
        match &self.stream {
            Some(sender) => request.with_stream_sender(sender),
            None => request,
        }
    }
}

/// Strict HTTP/1.1 parser for the finite relay profile.
#[derive(Clone, Copy, Debug)]
pub struct FiniteHttp1Parser<'a> {
    endpoint: &'a TrustedHttpsEndpoint,
    limits: &'a IngressLimits,
}

impl<'a> FiniteHttp1Parser<'a> {
    #[must_use]
    pub const fn new(endpoint: &'a TrustedHttpsEndpoint, limits: &'a IngressLimits) -> Self {
        Self { endpoint, limits }
    }

    pub fn parse(&self, raw: RawHttpRequest<'_>) -> Result<ParsedIngressRequest, IngressError> {
        self.parse_head(raw.head())?.finish(raw.body())
    }

    /// Parses and validates the request head without reading a body.
    pub fn parse_head(&self, head: &[u8]) -> Result<ParsedHead, IngressError> {
        let max_head = self
            .limits
            .max_request_target()
            .checked_add(self.limits.max_request_header_section())
            .and_then(|value| value.checked_add(MAX_METHOD_BYTES + 16))
            .ok_or(IngressError::InvalidLimits)?;
        if head.len() > max_head {
            return Err(IngressError::HeadersTooLarge);
        }
        let content = head.strip_suffix(b"\r\n\r\n").ok_or(IngressError::InvalidHead)?;
        let lines = split_crlf(content).ok_or(IngressError::InvalidHead)?;
        let (request_line, header_lines) = lines.split_first().ok_or(IngressError::InvalidHead)?;
        if header_lines.len() > self.limits.max_header_fields() {
            return Err(IngressError::TooManyHeaders);
        }

        let mut request_parts = request_line.split(|byte| *byte == b' ');
        let method = request_parts.next().ok_or(IngressError::InvalidHead)?;
        let target = request_parts.next().ok_or(IngressError::InvalidHead)?;
        let version = request_parts.next().ok_or(IngressError::InvalidHead)?;
        if request_parts.next().is_some()
            || method.is_empty()
            || target.is_empty()
            || version != b"HTTP/1.1"
            || method.len() > MAX_METHOD_BYTES
        {
            return Err(IngressError::InvalidHead);
        }
        if !is_field_name(std::str::from_utf8(method).map_err(|_| IngressError::InvalidHead)?) {
            return Err(IngressError::InvalidHead);
        }
        let method = std::str::from_utf8(method)
            .map_err(|_| IngressError::InvalidHead)?
            .to_owned();
        let target = parse_target(target, self.limits.max_request_target())?;

        let mut headers: Vec<(String, String)> = Vec::with_capacity(header_lines.len());
        let mut header_section_bytes = 2usize;
        let mut host: Option<String> = None;
        let mut content_length: Option<usize> = None;
        let mut transfer_encoding: Option<String> = None;

        for line in header_lines {
            if line.first().is_some_and(|byte| matches!(byte, b' ' | b'\t')) {
                return Err(IngressError::InvalidHeader);
            }
            header_section_bytes = header_section_bytes
                .checked_add(line.len().checked_add(2).ok_or(IngressError::HeadersTooLarge)?)
                .ok_or(IngressError::HeadersTooLarge)?;
            if header_section_bytes > self.limits.max_request_header_section() {
                return Err(IngressError::HeadersTooLarge);
            }
            let colon = line
                .iter()
                .position(|byte| *byte == b':')
                .ok_or(IngressError::InvalidHeader)?;
            let name = std::str::from_utf8(&line[..colon]).map_err(|_| IngressError::InvalidHeader)?;
            if !is_field_name(name) {
                return Err(IngressError::InvalidHeader);
            }
            let name = name.to_ascii_lowercase();
            let duplicate = headers.iter().any(|(existing, _)| existing == &name)
                || match name.as_str() {
                    "host" => host.is_some(),
                    "content-length" => content_length.is_some(),
                    "transfer-encoding" => transfer_encoding.is_some(),
                    _ => false,
                };
            if duplicate {
                return Err(IngressError::DuplicateHeader);
            }
            let value_bytes = &line[colon + 1..];
            if !is_valid_field_value(value_bytes) {
                return Err(IngressError::InvalidHeader);
            }
            let value = std::str::from_utf8(value_bytes)
                .map_err(|_| IngressError::InvalidHeader)?
                .trim_matches([' ', '\t'])
                .to_owned();
            match name.as_str() {
                "host" => host = Some(value),
                "content-length" => {
                    content_length = Some(parse_content_length(&value)?);
                }
                "transfer-encoding" => transfer_encoding = Some(value),
                "connection" | "proxy-connection" | "keep-alive" | "upgrade" | "http2-settings" | "te" | "trailer"
                | "expect" => return Err(IngressError::ForbiddenFramingHeader),
                "content-encoding" => return Err(IngressError::ContentCoding),
                "range" | "if-range" => return Err(IngressError::UnsupportedHeader),
                _ => headers.push((name, value)),
            }
        }

        let host = host.ok_or(IngressError::MissingHost)?;
        if !self.endpoint.origin().matches_authority(&host) {
            return Err(IngressError::HostMismatch);
        }
        let framing = match (content_length, transfer_encoding) {
            (Some(_), Some(_)) => return Err(IngressError::InvalidFraming),
            (Some(length), None) => {
                if length > self.limits.max_request_content() {
                    return Err(IngressError::ContentTooLarge);
                }
                if matches!(method.as_str(), "GET" | "HEAD") && length != 0 {
                    return Err(IngressError::BodyNotAllowed);
                }
                BodyFraming::ContentLength(length)
            }
            (None, Some(encoding)) => {
                if !encoding.eq_ignore_ascii_case("chunked") {
                    return Err(IngressError::InvalidFraming);
                }
                BodyFraming::Chunked
            }
            (None, None) => BodyFraming::Empty,
        };

        Ok(ParsedHead {
            method,
            target_uri: format!("{}{}", self.endpoint.origin().as_str(), target),
            headers,
            framing,
            max_request_content: self.limits.max_request_content(),
            header_section_bytes,
        })
    }
}

fn split_crlf(mut bytes: &[u8]) -> Option<Vec<&[u8]>> {
    let mut lines = Vec::new();
    while let Some(position) = bytes.windows(2).position(|window| window == b"\r\n") {
        let line = &bytes[..position];
        if line.contains(&b'\r') || line.contains(&b'\n') {
            return None;
        }
        lines.push(line);
        bytes = &bytes[position + 2..];
    }
    if bytes.is_empty() || bytes.contains(&b'\r') || bytes.contains(&b'\n') {
        return None;
    }
    lines.push(bytes);
    Some(lines)
}

fn parse_target(target: &[u8], max_target: usize) -> Result<String, IngressError> {
    if target.len() > max_target {
        return Err(IngressError::RequestTargetTooLarge);
    }
    if !target.starts_with(b"/") || target.contains(&b'#') {
        return Err(IngressError::InvalidTarget);
    }
    if target.iter().any(|byte| !matches!(byte, 0x21..=0x7e)) {
        return Err(IngressError::InvalidTarget);
    }
    String::from_utf8(target.to_vec()).map_err(|_| IngressError::InvalidTarget)
}

fn parse_content_length(value: &str) -> Result<usize, IngressError> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(IngressError::InvalidFraming);
    }
    value.parse::<usize>().map_err(|_| IngressError::InvalidFraming)
}

fn decode_chunked(raw: &[u8], max_content: usize) -> Result<Vec<u8>, IngressError> {
    let mut decoder = ChunkedBodyDecoder::new(max_content);
    let (progress, consumed) = decoder.push(raw)?;
    if consumed != raw.len() {
        return Err(IngressError::TrailingBytes);
    }
    match progress {
        ChunkedProgress::Complete => decoder.finish(),
        ChunkedProgress::NeedMore => Err(IngressError::BodyFraming),
    }
}

/// Incremental decoder for the HTTP/1.1 `chunked` transfer coding.
///
/// Chunk extensions and trailers are refused. The decoded content is bounded
/// by the same limit as an identity body.
#[derive(Clone, Debug)]
pub struct ChunkedBodyDecoder {
    state: ChunkState,
    line: Vec<u8>,
    decoded: Vec<u8>,
    max_content: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ChunkState {
    Size,
    Data { remaining: usize },
    DataCarriageReturn,
    DataLineFeed,
    TrailerLine,
    Done,
}

/// Whether more bytes are required to complete a chunked body.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChunkedProgress {
    NeedMore,
    Complete,
}

impl ChunkedBodyDecoder {
    #[must_use]
    pub const fn new(max_content: usize) -> Self {
        Self {
            state: ChunkState::Size,
            line: Vec::new(),
            decoded: Vec::new(),
            max_content,
        }
    }

    /// Consumes as many bytes as possible and returns the number consumed.
    pub fn push(&mut self, bytes: &[u8]) -> Result<(ChunkedProgress, usize), IngressError> {
        let mut offset = 0usize;
        loop {
            match self.state {
                ChunkState::Done => {
                    if offset == bytes.len() {
                        return Ok((ChunkedProgress::Complete, offset));
                    }
                    return Err(IngressError::TrailingBytes);
                }
                ChunkState::Data { remaining } => {
                    if offset == bytes.len() {
                        return Ok((ChunkedProgress::NeedMore, offset));
                    }
                    let take = remaining.min(bytes.len() - offset);
                    if self.decoded.len().saturating_add(take) > self.max_content {
                        return Err(IngressError::ContentTooLarge);
                    }
                    self.decoded.extend_from_slice(&bytes[offset..offset + take]);
                    offset += take;
                    let remaining = remaining - take;
                    self.state = if remaining == 0 {
                        ChunkState::DataCarriageReturn
                    } else {
                        ChunkState::Data { remaining }
                    };
                }
                ChunkState::DataCarriageReturn => {
                    if offset == bytes.len() {
                        return Ok((ChunkedProgress::NeedMore, offset));
                    }
                    if bytes[offset] != b'\r' {
                        return Err(IngressError::ChunkedBody);
                    }
                    offset += 1;
                    self.state = ChunkState::DataLineFeed;
                }
                ChunkState::DataLineFeed => {
                    if offset == bytes.len() {
                        return Ok((ChunkedProgress::NeedMore, offset));
                    }
                    if bytes[offset] != b'\n' {
                        return Err(IngressError::ChunkedBody);
                    }
                    offset += 1;
                    self.state = ChunkState::Size;
                }
                ChunkState::Size | ChunkState::TrailerLine => {
                    if offset == bytes.len() {
                        return Ok((ChunkedProgress::NeedMore, offset));
                    }
                    let byte = bytes[offset];
                    offset += 1;
                    self.line.push(byte);
                    if self.line.len() > MAX_CHUNK_LINE_BYTES {
                        return Err(IngressError::ChunkedBody);
                    }
                    if byte != b'\n' {
                        continue;
                    }
                    if self.line.len() < 2 || self.line[self.line.len() - 2] != b'\r' {
                        return Err(IngressError::ChunkedBody);
                    }
                    let line = &self.line[..self.line.len() - 2];
                    if matches!(self.state, ChunkState::TrailerLine) {
                        if !line.is_empty() {
                            return Err(IngressError::ChunkedBody);
                        }
                        self.line.clear();
                        self.state = ChunkState::Done;
                        continue;
                    }
                    let size = parse_chunk_size(line)?;
                    self.line.clear();
                    self.state = if size == 0 {
                        ChunkState::TrailerLine
                    } else {
                        ChunkState::Data { remaining: size }
                    };
                }
            }
        }
    }

    pub fn finish(self) -> Result<Vec<u8>, IngressError> {
        if self.state == ChunkState::Done {
            Ok(self.decoded)
        } else {
            Err(IngressError::BodyFraming)
        }
    }
}

fn parse_chunk_size(line: &[u8]) -> Result<usize, IngressError> {
    if line.is_empty() || line.contains(&b';') {
        return Err(IngressError::ChunkedBody);
    }
    let mut value = 0usize;
    for byte in line {
        let digit = match byte {
            b'0'..=b'9' => (byte - b'0') as usize,
            b'a'..=b'f' => (byte - b'a' + 10) as usize,
            b'A'..=b'F' => (byte - b'A' + 10) as usize,
            _ => return Err(IngressError::ChunkedBody),
        };
        value = value
            .checked_mul(16)
            .and_then(|current| current.checked_add(digit))
            .ok_or(IngressError::ContentTooLarge)?;
    }
    Ok(value)
}

mod constants;
use constants::MAX_CHUNK_LINE_BYTES;
use constants::MAX_METHOD_BYTES;
