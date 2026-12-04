//! Fetching a page, and deciding whether to believe the way it came back.

use std::io::Read;
use std::net::IpAddr;
use std::time::Duration;

use async_trait::async_trait;
use flate2::read::{GzDecoder, ZlibDecoder};
use thiserror::Error;
use trogonai_harness_host::{CancelToken, Clock};
use trogonai_harness_types::HttpStatus;

use crate::http_response::MAX_BODY_BYTES;
use crate::url_policy::{self, Redirect, UrlRejectionError, ValidatedUrl};

mod constants;
use constants::{DEFAULT_HOP_TIMEOUT, MAX_REDIRECT_HOPS, MULTIPLE_ENCODINGS};

/// The point on the clock's monotonic scale past which a fetch gives up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Deadline {
    /// Elapsed time since host start at which the fetch expires.
    pub at: Duration,
}

impl Deadline {
    /// The deadline reached by waiting `timeout` from the clock's present.
    #[must_use]
    pub fn after(clock: &dyn Clock, timeout: Duration) -> Self {
        Self {
            at: clock.elapsed().saturating_add(timeout),
        }
    }

    /// Whether the clock has already reached it.
    #[must_use]
    pub fn is_past(self, clock: &dyn Clock) -> bool {
        clock.elapsed() >= self.at
    }
}

/// What a caller may say about how much one fetch is allowed to do.
#[derive(Debug, Clone, Default)]
pub struct FetchOptions {
    /// The most decoded body bytes to keep, or [`None`] for [`MAX_BODY_BYTES`].
    pub max_body_bytes: Option<usize>,
    /// When the whole fetch expires, or [`None`] to give each hop its own
    /// [`DEFAULT_HOP_TIMEOUT`].
    pub deadline: Option<Deadline>,
    /// The token a caller cancels through.
    pub cancel: Option<CancelToken>,
}

impl FetchOptions {
    /// The body cap this call actually runs under.
    #[must_use]
    pub fn body_cap(&self) -> usize {
        self.max_body_bytes.filter(|cap| *cap != 0).unwrap_or(MAX_BODY_BYTES)
    }

    /// The same options with a deadline on them, so no hop can wait forever.
    #[must_use]
    pub fn for_hop(&self, clock: &dyn Clock) -> Self {
        Self {
            max_body_bytes: Some(self.body_cap()),
            deadline: Some(
                self.deadline
                    .unwrap_or_else(|| Deadline::after(clock, DEFAULT_HOP_TIMEOUT)),
            ),
            cancel: self.cancel.clone(),
        }
    }

    /// Fails when the caller has cancelled or the deadline has gone by.
    ///
    /// This is what a seam implementation is expected to call between the steps
    /// it takes, which is the only place a cancellation can be noticed once a
    /// hop is under way.
    ///
    /// # Errors
    ///
    /// [`TransportFailure::Cancelled`] or [`TransportFailure::Timeout`].
    pub fn check_control(&self, clock: &dyn Clock) -> Result<(), TransportFailureError> {
        if self.cancel.as_ref().is_some_and(CancelToken::is_cancelled) {
            return Err(TransportFailureError::Cancelled);
        }
        if self.deadline.is_some_and(|deadline| deadline.is_past(clock)) {
            return Err(TransportFailureError::Timeout);
        }
        Ok(())
    }
}

/// What went wrong underneath the driver.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TransportFailureError {
    /// The caller cancelled.
    #[error("the fetch was cancelled")]
    Cancelled,
    /// The deadline went by.
    #[error("the fetch ran out of time")]
    Timeout,
    /// Anything else the machine ran into.
    #[error("{0}")]
    Network(String),
}

/// The name [`TransportFailureError`] had before every error type ended in `Error`.
pub type TransportFailure = TransportFailureError;

impl TransportFailureError {
    /// The name this failure is recorded and reported under.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Cancelled => "Canceled",
            Self::Timeout => "Timeout",
            Self::Network(name) => name,
        }
    }
}

/// Turning a hostname into the addresses a fetch may be pointed at.
#[async_trait]
pub trait AddressResolver: Send + Sync {
    /// Answers with every address `host` is reachable at.
    ///
    /// # Errors
    ///
    /// [`TransportFailureError`] when the lookup cannot be finished.
    async fn resolve(
        &self,
        host: &str,
        port: u16,
        options: &FetchOptions,
    ) -> Result<Vec<IpAddr>, TransportFailureError>;
}

/// Making one request against addresses that have already been admitted.
#[async_trait]
pub trait PinnedConnector: Send + Sync {
    /// Requests `target` and reads the whole response.
    ///
    /// # Errors
    ///
    /// [`TransportFailureError`] when the request cannot be finished.
    async fn get(
        &self,
        target: &PinnedTarget<'_>,
        options: &FetchOptions,
    ) -> Result<ConnectorResponse, TransportFailureError>;
}

/// The two seams a fetch runs over.
#[derive(Clone, Copy)]
pub struct Transport<'seam> {
    /// Where a hostname's addresses come from.
    pub resolver: &'seam dyn AddressResolver,
    /// What makes the request.
    pub connector: &'seam dyn PinnedConnector,
}

/// A request that has been decided down to which addresses it may go to.
///
/// The addresses travel with the request because the name was looked up once
/// and admitted once. A connector that resolved the host again could be handed
/// a different answer than the one the policy passed, which is the whole of
/// what pinning prevents.
#[derive(Debug, Clone, Copy)]
pub struct PinnedTarget<'target> {
    /// Where the request is going.
    pub url: &'target ValidatedUrl,
    /// The only addresses the connector may dial.
    pub admitted_addresses: &'target [IpAddr],
    /// The name TLS has to see a certificate for.
    pub tls_server_name: &'target str,
    /// The `Host` header, carrying a port when the URL named one.
    pub host_header: &'target str,
}

/// What one hop came back with.
#[derive(Debug, Clone)]
pub struct ConnectorResponse {
    /// The code on the status line.
    pub status: HttpStatus,
    /// The body, still encoded the way the server sent it.
    pub body: Vec<u8>,
    /// The `Location` field, when there was one.
    pub location: Option<Vec<u8>>,
    /// The `Content-Encoding` field, when there was one.
    pub content_encoding: Option<Vec<u8>>,
    /// How many `Content-Encoding` fields arrived.
    pub content_encoding_count: usize,
    /// The `Content-Type` field, when there was one.
    pub content_type: Option<Vec<u8>>,
}

/// A coding a body may have been compressed with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    /// `gzip`.
    Gzip,
    /// `deflate`, which on the wire is zlib.
    Deflate,
    /// `zstd`.
    Zstd,
}

/// What a `Content-Encoding` field said.
///
/// Naming identity apart from the codings that need decoding is the same distinction, made
/// where the type system can hold it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentEncoding {
    /// The body is already what it says it is.
    Identity,
    /// The body has to be decoded before it means anything.
    Compressed(Compression),
}

/// Reads a `Content-Encoding` field value.
///
/// [`None`] for a coding this fetcher will not decode, which is a refusal to
/// report rather than an error to raise: what the server said is handed back to
/// the model.
#[must_use]
pub fn parse_content_encoding(encoding: &[u8]) -> Option<ContentEncoding> {
    if encoding.eq_ignore_ascii_case(b"identity") {
        return Some(ContentEncoding::Identity);
    }
    if encoding.eq_ignore_ascii_case(b"gzip") {
        return Some(ContentEncoding::Compressed(Compression::Gzip));
    }
    if encoding.eq_ignore_ascii_case(b"deflate") {
        return Some(ContentEncoding::Compressed(Compression::Deflate));
    }
    if encoding.eq_ignore_ascii_case(b"zstd") {
        return Some(ContentEncoding::Compressed(Compression::Zstd));
    }
    None
}

/// Why a compressed body could not be turned back into bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum DecodeFailureError {
    /// Decoding it would go over the cap.
    #[error("the decoded body is over the cap")]
    TooLarge,
    /// The bytes are not what the coding said they were.
    #[error("the compressed body could not be decoded")]
    Malformed,
}

/// The name [`DecodeFailureError`] had before every error type ended in `Error`.
pub type DecodeFailure = DecodeFailureError;

/// Decodes a compressed body, refusing anything that would exceed `cap`.
///
/// The decoder is stopped one byte past the cap rather than after it, so a body
/// that lands exactly on the limit is kept and the one after it is refused
/// without the rest of the stream ever being held in memory.
///
/// # Errors
///
/// [`DecodeFailureError`].
pub fn decode_content_encoding(
    compression: Compression,
    encoded: &[u8],
    cap: usize,
) -> Result<Vec<u8>, DecodeFailureError> {
    let overflow_limit = u64::try_from(cap).unwrap_or(u64::MAX).saturating_add(1);
    let mut decoded = Vec::new();
    match compression {
        Compression::Gzip => read_capped(GzDecoder::new(encoded), overflow_limit, &mut decoded)?,
        Compression::Deflate => {
            read_capped(ZlibDecoder::new(encoded), overflow_limit, &mut decoded)?;
        }
        Compression::Zstd => {
            let decoder =
                ruzstd::decoding::StreamingDecoder::new(encoded).map_err(|_| DecodeFailureError::Malformed)?;
            read_capped(decoder, overflow_limit, &mut decoded)?;
        }
    }
    if decoded.len() > cap {
        return Err(DecodeFailureError::TooLarge);
    }
    Ok(decoded)
}

/// Reads at most `limit` bytes out of a decoder.
fn read_capped(source: impl Read, limit: u64, into: &mut Vec<u8>) -> Result<(), DecodeFailureError> {
    source
        .take(limit)
        .read_to_end(into)
        .map(|_| ())
        .map_err(|_| DecodeFailureError::Malformed)
}

/// A page that arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchSuccess {
    /// The URL the body actually came from, after every redirect that was
    /// followed.
    pub final_url: String,
    /// The status it came back with.
    pub status: HttpStatus,
    /// The body, decoded.
    pub body: Vec<u8>,
    /// The `Content-Type` field, when there was one.
    pub content_type: Option<Vec<u8>>,
}

/// Why a response that did arrive is not a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseFailureKind {
    /// The status was outside the success class.
    NonSuccessStatus,
    /// The body was encoded in a way this fetcher will not accept.
    UnexpectedContentEncoding,
}

/// A response that arrived and cannot be shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseFailure {
    /// Which of the two it is.
    pub kind: ResponseFailureKind,
    /// The status it arrived with.
    pub status: HttpStatus,
    /// The body as it arrived, for a preview.
    pub body: Vec<u8>,
    /// What the `Content-Encoding` field said.
    pub content_encoding: Option<Vec<u8>>,
}

/// The three ways a fetch ends having reached the far side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchOutcome {
    /// A page.
    Success(FetchSuccess),
    /// A response that is not a page.
    Failure(ResponseFailure),
    /// A redirect to another host, handed back rather than followed, because it
    /// is a new destination and gets its own admission decision.
    CrossHostRedirect(String),
}

/// Why a fetch could not be carried out at all.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FetchError {
    /// The resolver answered with nothing.
    #[error("the resolver returned no addresses")]
    NoAddressReturned,
    /// The resolver answered with an address the policy will not dial.
    #[error("the resolver answered with a non-public address")]
    NonPublicDnsAnswer,
    /// A redirect status arrived without a `Location`.
    #[error("the redirect carried no location")]
    MissingRedirectLocation,
    /// Still redirecting after [`MAX_REDIRECT_HOPS`].
    #[error("the redirect limit was exceeded")]
    RedirectLimitExceeded,
    /// The decoded body is over the cap.
    #[error("the decoded body is over the cap")]
    BodyTooLarge,
    /// The `Location` header led somewhere the policy refuses.
    #[error("the redirect location was refused: {0}")]
    Redirect(#[from] UrlRejectionError),
    /// A hop could not be finished.
    #[error(transparent)]
    Transport(#[from] TransportFailureError),
}

impl FetchError {
    /// The name this failure is recorded and reported under.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::NoAddressReturned => "NoAddressReturned",
            Self::NonPublicDnsAnswer => "NonPublicDnsAnswer",
            Self::MissingRedirectLocation => "MissingRedirectLocation",
            Self::RedirectLimitExceeded => "RedirectLimitExceeded",
            Self::BodyTooLarge => "BodyTooLarge",
            Self::Redirect(rejection) => rejection.name(),
            Self::Transport(failure) => failure.name(),
        }
    }
}

/// Fetches `initial`, following same-host redirects.
///
/// # Errors
///
/// [`FetchError`] when no hop could be completed. A response that arrived and
/// is unusable is an [`FetchOutcome::Failure`] rather than an error, because it
/// is something the model is told about and can act on.
pub async fn fetch(
    clock: &dyn Clock,
    initial: &ValidatedUrl,
    options: &FetchOptions,
    transport: Transport<'_>,
) -> Result<FetchOutcome, FetchError> {
    let mut current = initial.clone();

    for _hop in 0..=MAX_REDIRECT_HOPS {
        let hop_options = options.for_hop(clock);
        let addresses = resolve_addresses(&current, &hop_options, transport.resolver).await?;

        if addresses.is_empty() {
            return Err(FetchError::NoAddressReturned);
        }
        if !addresses.iter().copied().all(url_policy::is_public_address) {
            return Err(FetchError::NonPublicDnsAnswer);
        }

        let host = host_header(&current);
        let response = transport
            .connector
            .get(
                &PinnedTarget {
                    url: &current,
                    admitted_addresses: &addresses,
                    tls_server_name: current.canonical_host(),
                    host_header: &host,
                },
                &hop_options,
            )
            .await?;

        if is_redirect_status(response.status) {
            let location = response
                .location
                .as_deref()
                .ok_or(FetchError::MissingRedirectLocation)?;
            let location = std::str::from_utf8(location).map_err(|_| UrlRejectionError::MalformedLocation)?;
            match url_policy::redirect_target(&current, location)? {
                Redirect::Follow(target) => {
                    current = *target;
                    continue;
                }
                Redirect::CrossHost(url) => return Ok(FetchOutcome::CrossHostRedirect(url)),
            }
        }

        let ConnectorResponse {
            status,
            body,
            location: _,
            content_encoding,
            content_encoding_count,
            content_type,
        } = response;

        if content_encoding_count > 1 {
            return Ok(unexpected_content_encoding(
                status,
                content_encoding.unwrap_or_else(|| MULTIPLE_ENCODINGS.to_vec()),
            ));
        }

        let encoding = match content_encoding.as_deref() {
            Some(field) => match parse_content_encoding(field) {
                Some(encoding) => encoding,
                None => return Ok(unexpected_content_encoding(status, field.to_vec())),
            },
            None => ContentEncoding::Identity,
        };

        if let ContentEncoding::Compressed(compression) = encoding {
            let field = content_encoding.unwrap_or_default();
            if !is_success_status(status) {
                return Ok(unexpected_content_encoding(status, field));
            }
            let decoded = match decode_content_encoding(compression, &body, options.body_cap()) {
                Ok(decoded) => decoded,
                Err(DecodeFailureError::TooLarge) => return Err(FetchError::BodyTooLarge),
                Err(DecodeFailureError::Malformed) => {
                    return Ok(unexpected_content_encoding(status, field));
                }
            };
            return Ok(FetchOutcome::Success(FetchSuccess {
                final_url: current.retrieval_url().to_owned(),
                status,
                body: decoded,
                content_type,
            }));
        }

        if !is_success_status(status) {
            return Ok(FetchOutcome::Failure(ResponseFailure {
                kind: ResponseFailureKind::NonSuccessStatus,
                status,
                body,
                content_encoding: None,
            }));
        }

        return Ok(FetchOutcome::Success(FetchSuccess {
            final_url: current.retrieval_url().to_owned(),
            status,
            body,
            content_type,
        }));
    }

    Err(FetchError::RedirectLimitExceeded)
}

/// The refusal a body encoded in an unusable way comes back as.
fn unexpected_content_encoding(status: HttpStatus, encoding: Vec<u8>) -> FetchOutcome {
    FetchOutcome::Failure(ResponseFailure {
        kind: ResponseFailureKind::UnexpectedContentEncoding,
        status,
        body: Vec::new(),
        content_encoding: Some(encoding),
    })
}

/// The addresses a hop is allowed to dial.
///
/// A URL written as a literal address was already admitted when it was
/// normalized, and asking a resolver about it would only invite a different
/// answer.
async fn resolve_addresses(
    target: &ValidatedUrl,
    options: &FetchOptions,
    resolver: &dyn AddressResolver,
) -> Result<Vec<IpAddr>, TransportFailureError> {
    if let Some(literal) = target.literal_address() {
        return Ok(vec![literal]);
    }
    resolver.resolve(target.canonical_host(), target.port(), options).await
}

/// The `Host` header for a target.
fn host_header(target: &ValidatedUrl) -> String {
    let host = host_for_header(target.canonical_host());
    match target.explicit_port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    }
}

/// A host as it has to be written in a header field.
///
/// An IPv6 literal is bracketed, because otherwise its own colons cannot be
/// told from the one that introduces a port.
fn host_for_header(canonical_host: &str) -> String {
    if canonical_host.contains(':') {
        format!("[{canonical_host}]")
    } else {
        canonical_host.to_owned()
    }
}

/// Whether a status means the body is somewhere else.
const fn is_redirect_status(status: HttpStatus) -> bool {
    matches!(status.code(), 301 | 302 | 303 | 307 | 308)
}

/// Whether a status is in the success class.
const fn is_success_status(status: HttpStatus) -> bool {
    matches!(status.code(), 200..=299)
}

#[cfg(test)]
mod tests;
