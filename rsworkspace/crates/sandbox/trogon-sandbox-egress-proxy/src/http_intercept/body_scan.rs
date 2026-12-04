//! Request bodies relayed while they stream: scanned for sentinels, framed
//! again as chunked, or both.

use std::collections::BTreeSet;

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use trogon_sandbox_contract::SecretName;

use super::{BodyLine, HttpInterceptError, TrailerBytes, fill_more, fill_to, find_crlf, read_chunk_line};
use crate::framing::Framing;
use crate::head_parse_error::HeadParseError;
use crate::refusal_error::RefusalError;
use crate::secret_substitution::{Scanner, SubstitutionScope};

/// A request body relayed to the upstream: the bytes sent and the bindings
/// whose sentinel was swapped for the real value on the way.
#[derive(Debug, Default)]
pub(crate) struct RelayedBody {
    pub(crate) sent: u64,
    pub(crate) substituted: BTreeSet<SecretName>,
}

impl RelayedBody {
    pub(crate) fn unscanned(sent: u64) -> Self {
        Self {
            sent,
            substituted: BTreeSet::new(),
        }
    }
}

/// [`relay_request_body`] passing the body through `scope`'s scanner. A
/// sentinel split across reads or chunks is still found, since the scanner
/// holds back the tail that could grow into one. `outgoing` is the framing
/// the upstream is told about: the body's own, or chunked when its length
/// can change.
pub(crate) async fn relay_scanned_body<C, U>(
    client: &mut C,
    buf: &mut Vec<u8>,
    upstream: &mut U,
    incoming: Framing,
    outgoing: Framing,
    scope: &SubstitutionScope,
) -> Result<RelayedBody, HttpInterceptError>
where
    C: AsyncRead + Unpin,
    U: AsyncWrite + Unpin,
{
    relay_scanned(client, buf, upstream, incoming, outgoing, scope, Trailers::Forward).await
}

/// [`relay_scanned_body`] for a body the workload's HTTP stack would frame again, which carries no
/// trailers.
pub(crate) async fn relay_scanned_body_without_trailers<C, U>(
    client: &mut C,
    buf: &mut Vec<u8>,
    upstream: &mut U,
    incoming: Framing,
    outgoing: Framing,
    scope: &SubstitutionScope,
) -> Result<RelayedBody, HttpInterceptError>
where
    C: AsyncRead + Unpin,
    U: AsyncWrite + Unpin,
{
    relay_scanned(client, buf, upstream, incoming, outgoing, scope, Trailers::Drop).await
}

async fn relay_scanned<C, U>(
    client: &mut C,
    buf: &mut Vec<u8>,
    upstream: &mut U,
    incoming: Framing,
    outgoing: Framing,
    scope: &SubstitutionScope,
    trailers: Trailers,
) -> Result<RelayedBody, HttpInterceptError>
where
    C: AsyncRead + Unpin,
    U: AsyncWrite + Unpin,
{
    let mut scanner = scope.scanner();
    let relayed = scan_body(client, buf, upstream, incoming, outgoing, Some(&mut scanner), trailers).await;
    scope.report(&scanner.take_flagged()).await;
    Ok(RelayedBody {
        sent: relayed?,
        substituted: scanner.take_substituted(),
    })
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Trailers {
    Forward,
    Drop,
}

/// [`relay_scanned_body`] without a scanner: the body goes through as it is
/// and only its framing changes to `outgoing`.
pub(crate) async fn relay_rechunked_body<C, U>(
    client: &mut C,
    buf: &mut Vec<u8>,
    upstream: &mut U,
    incoming: Framing,
    outgoing: Framing,
) -> Result<u64, HttpInterceptError>
where
    C: AsyncRead + Unpin,
    U: AsyncWrite + Unpin,
{
    scan_body(client, buf, upstream, incoming, outgoing, None, Trailers::Forward).await
}

/// [`relay_rechunked_body`] for a body the workload's HTTP stack would frame again, which carries
/// no trailers.
pub(crate) async fn relay_rechunked_body_without_trailers<C, U>(
    client: &mut C,
    buf: &mut Vec<u8>,
    upstream: &mut U,
    incoming: Framing,
    outgoing: Framing,
) -> Result<u64, HttpInterceptError>
where
    C: AsyncRead + Unpin,
    U: AsyncWrite + Unpin,
{
    scan_body(client, buf, upstream, incoming, outgoing, None, Trailers::Drop).await
}

async fn scan_body<C, U>(
    client: &mut C,
    buf: &mut Vec<u8>,
    upstream: &mut U,
    incoming: Framing,
    outgoing: Framing,
    mut scanner: Option<&mut Scanner<'_>>,
    keep: Trailers,
) -> Result<u64, HttpInterceptError>
where
    C: AsyncRead + Unpin,
    U: AsyncWrite + Unpin,
{
    let chunked_out = outgoing == Framing::Chunked;
    let mut sent = 0u64;
    let mut released = Vec::new();
    let mut trailers = Vec::new();
    match incoming {
        Framing::None => return Ok(0),
        Framing::ContentLength(length) => {
            let mut remaining = length;
            while remaining > 0 {
                let piece = take_piece(client, buf, remaining).await?;
                remaining -= piece.len();
                feed(scanner.as_deref_mut(), &piece, &mut released);
                sent += emit(upstream, &mut released, chunked_out).await?;
            }
        }
        Framing::Chunked => loop {
            let line_end = find_crlf(client, buf, 0, BodyLine::ChunkSize).await?;
            let size = read_chunk_line(&buf[..line_end])?;
            buf.drain(..line_end + 2);
            if size == 0 {
                let mut counted = TrailerBytes::default();
                loop {
                    let line_end = find_crlf(client, buf, 0, BodyLine::Trailer(counted)).await?;
                    let empty = line_end == 0;
                    counted.take(&buf[..line_end])?;
                    trailers.extend(buf.drain(..line_end + 2));
                    if empty {
                        break;
                    }
                }
                break;
            }
            let mut remaining = size;
            while remaining > 0 {
                let piece = take_piece(client, buf, remaining).await?;
                remaining -= piece.len();
                feed(scanner.as_deref_mut(), &piece, &mut released);
                sent += emit(upstream, &mut released, chunked_out).await?;
            }
            fill_to(client, buf, 2).await?;
            if &buf[..2] != b"\r\n" {
                return Err(HttpInterceptError::Refused(RefusalError::UnparsedBody(
                    HeadParseError::ExpectedLfAfterChunkData,
                )));
            }
            buf.drain(..2);
        },
    }
    if let Some(scanner) = scanner {
        scanner.finish(&mut released);
    }
    sent += emit(upstream, &mut released, chunked_out).await?;
    if chunked_out {
        let last: &[u8] = if trailers.is_empty() || keep == Trailers::Drop {
            b"\r\n"
        } else {
            &trailers
        };
        upstream
            .write_all(b"0\r\n")
            .await
            .map_err(HttpInterceptError::UpstreamWrite)?;
        upstream
            .write_all(last)
            .await
            .map_err(HttpInterceptError::UpstreamWrite)?;
        sent += 3 + last.len() as u64;
    }
    Ok(sent)
}

fn feed(scanner: Option<&mut Scanner<'_>>, piece: &[u8], released: &mut Vec<u8>) {
    match scanner {
        Some(scanner) => scanner.feed(piece, released),
        None => released.extend_from_slice(piece),
    }
}

async fn take_piece<C>(client: &mut C, buf: &mut Vec<u8>, remaining: usize) -> Result<Vec<u8>, HttpInterceptError>
where
    C: AsyncRead + Unpin,
{
    if buf.is_empty() {
        fill_more(client, buf).await?;
    }
    let take = buf.len().min(remaining);
    Ok(buf.drain(..take).collect())
}

async fn emit<U>(upstream: &mut U, released: &mut Vec<u8>, chunked: bool) -> Result<u64, HttpInterceptError>
where
    U: AsyncWrite + Unpin,
{
    if released.is_empty() {
        return Ok(0);
    }
    let mut framed = Vec::with_capacity(released.len() + 16);
    if chunked {
        framed.extend_from_slice(format!("{:x}\r\n", released.len()).as_bytes());
        framed.extend_from_slice(released);
        framed.extend_from_slice(b"\r\n");
    } else {
        framed.extend_from_slice(released);
    }
    released.clear();
    upstream
        .write_all(&framed)
        .await
        .map_err(HttpInterceptError::UpstreamWrite)?;
    Ok(framed.len() as u64)
}
