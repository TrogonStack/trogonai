use std::cell::Cell;
use std::io;
use std::time::Duration;

use futures::stream;

use super::{FetchError, collect};

type Chunk = Result<&'static [u8], io::Error>;

/// A body over the limit stops at the chunk that takes it there, whatever its
/// reported size was; the rest is never read.
#[tokio::test]
async fn a_body_over_the_limit_is_read_no_further() {
    let read = Cell::new(0);
    let chunks: [Chunk; 4] = [Ok(b"abcd"), Ok(b"efgh"), Ok(b"ijkl"), Ok(b"mnop")];
    let body = stream::iter(chunks.into_iter().inspect(|_| read.set(read.get() + 1)));
    let outcome = collect(body, 0, 10).await;
    assert!(
        matches!(outcome, Err(FetchError::RanPastLimit { max: 10 })),
        "{outcome:?}"
    );
    assert_eq!(read.get(), 3);
}

/// The limit itself is within the limit.
#[tokio::test]
async fn a_body_of_exactly_the_limit_is_read_whole() {
    let chunks: [Chunk; 2] = [Ok(b"abcd"), Ok(b"efgh")];
    let bytes = collect(stream::iter(chunks), 2, 8).await.expect("within the limit");
    assert_eq!(bytes, b"abcdefgh");
}

/// A platform that overstates a file's size does not make the buffer larger
/// than the limit.
#[tokio::test]
async fn an_overstated_size_allocates_no_more_than_the_limit() {
    let chunks: [Chunk; 1] = [Ok(b"abc")];
    let bytes = collect(stream::iter(chunks), 1_000_000, 8)
        .await
        .expect("within the limit");
    assert_eq!(bytes, b"abc");
    assert!(bytes.capacity() <= 8, "{}", bytes.capacity());
}

/// A body cut short is worth another delivery, and what arrived is not a file.
#[tokio::test]
async fn a_body_that_breaks_off_is_transient() {
    let chunks: [Chunk; 2] = [Ok(b"abcd"), Err(io::Error::from(io::ErrorKind::BrokenPipe))];
    let outcome = collect(stream::iter(chunks), 8, 8).await;
    assert!(
        matches!(outcome, Err(FetchError::Transient { retry_after: None, .. })),
        "{outcome:?}"
    );
}

/// A failure keeps its kind, and its wait, when its cause is turned into
/// another error type.
#[test]
fn mapping_the_cause_keeps_the_kind_and_the_wait() {
    let wait = Duration::from_secs(3);
    let mapped = FetchError::Transient {
        source: io::Error::from(io::ErrorKind::TimedOut),
        retry_after: Some(wait),
    }
    .map_source(|source| io::Error::other(source.to_string()));
    assert!(
        matches!(mapped, FetchError::Transient { retry_after: Some(w), .. } if w == wait),
        "{mapped:?}"
    );
    let refused = FetchError::<io::Error>::TooLarge { size: 9, max: 8 }.map_source(|source| source);
    assert!(matches!(refused, FetchError::TooLarge { size: 9, max: 8 }));
}

#[test]
fn a_retry_after_is_read_in_seconds_whole_or_not() {
    assert_eq!(super::retry_after("2"), Some(Duration::from_secs(2)));
    assert_eq!(super::retry_after(" 2.5 "), Some(Duration::from_millis(2500)));
    for not_a_wait in ["", "-1", "NaN", "inf", "Wed, 21 Oct 2026 07:28:00 GMT"] {
        assert_eq!(super::retry_after(not_a_wait), None, "{not_a_wait:?}");
    }
}
