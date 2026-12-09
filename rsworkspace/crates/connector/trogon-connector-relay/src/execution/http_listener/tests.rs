use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};

use tokio::io::ReadBuf;

use super::*;
use crate::execution::{HttpEffectResponse, TransportLimits};

struct CountingReader<S> {
    inner: S,
    read: Arc<AtomicUsize>,
}

impl<S> AsyncRead for CountingReader<S>
where
    S: AsyncRead + Unpin,
{
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        let result = Pin::new(&mut self.inner).poll_read(context, buffer);
        if result.is_ready() {
            self.read.fetch_add(buffer.filled().len() - before, Ordering::SeqCst);
        }
        result
    }
}

fn bounded_limits() -> IngressLimits {
    IngressLimits::new(
        TransportLimits {
            max_request_content: 1024,
            max_request_header_section: 64,
            max_header_fields: 8,
            max_request_target: 32,
            ..TransportLimits::platform()
        },
        4,
    )
    .unwrap()
}

#[tokio::test]
async fn oversized_head_is_refused_within_the_read_bound() {
    let endpoint =
        TrustedHttpsEndpoint::from_terminated_tls(TrustedHttpsOrigin::parse("https://relay.example.invalid").unwrap());
    let limits = bounded_limits();
    let (mut writer, reader) = tokio::io::duplex(1024);
    let read = Arc::new(AtomicUsize::new(0));
    let mut reader = CountingReader {
        inner: reader,
        read: Arc::clone(&read),
    };
    let mut request = b"POST /x HTTP/1.1\r\nHost: relay.example.invalid\r\nX-Fill: ".to_vec();
    request.extend_from_slice(&vec![b'a'; 5000]);
    request.extend_from_slice(b"\r\n\r\n");
    let writer = tokio::spawn(async move {
        let _ = writer.write_all(&request).await;
    });

    let result = read_request(
        &mut reader,
        &endpoint,
        &limits,
        IngressDeadline::start(Duration::from_secs(1)),
    )
    .await;

    assert!(result.is_err());
    assert!(read.load(Ordering::SeqCst) <= 144 + 4096);
    writer.abort();
}

#[tokio::test]
async fn chunked_wire_bytes_are_bounded_independently_of_decoded_content() {
    let endpoint =
        TrustedHttpsEndpoint::from_terminated_tls(TrustedHttpsOrigin::parse("https://relay.example.invalid").unwrap());
    let limits = bounded_limits();
    let (mut writer, reader) = tokio::io::duplex(1024);
    let read = Arc::new(AtomicUsize::new(0));
    let mut reader = CountingReader {
        inner: reader,
        read: Arc::clone(&read),
    };
    let head = b"POST /x HTTP/1.1\r\nHost: relay.example.invalid\r\nTransfer-Encoding: chunked\r\n\r\n";
    let chunk = format!("{:0>16}\r\nX\r\n", "1").into_bytes();
    let mut body = Vec::new();
    while body.len() < 20_000 {
        body.extend_from_slice(&chunk);
    }
    let writer = tokio::spawn(async move {
        let _ = writer.write_all(head).await;
        let _ = writer.write_all(&body).await;
    });

    let result = read_request(
        &mut reader,
        &endpoint,
        &limits,
        IngressDeadline::start(Duration::from_secs(1)),
    )
    .await;

    assert!(result.is_err());
    assert!(read.load(Ordering::SeqCst) <= max_transfer_coded_body(1024) + head.len() + 4096);
    writer.abort();
}

#[tokio::test]
async fn rejected_response_framing_releases_only_the_synthetic_failure() {
    let upstream = IngressResponse::from_upstream(HttpEffectResponse::from_provider(
        200,
        vec![("x-invalid".to_owned(), b"bad\r\nheader".to_vec())],
        b"upstream fixture body".to_vec(),
    ));
    let expected = IngressResponse::from_failure(IngressFailure::InternalConnectionFailure);
    let (mut writer, mut reader) = tokio::io::duplex(4096);

    write_response(
        &mut writer,
        &upstream,
        "GET",
        IngressDeadline::start(Duration::from_secs(1)),
        1024,
    )
    .await
    .unwrap();
    drop(writer);

    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).await.unwrap();
    let offset = find_head_end(&bytes).unwrap();
    assert!(bytes.starts_with(format!("HTTP/1.1 {} ", expected.status()).as_bytes()));
    assert_eq!(&bytes[offset..], expected.body());
}
