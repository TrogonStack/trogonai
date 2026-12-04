use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll};

use futures_executor::block_on;

use super::*;

fn scripted(chunks: &[&[u8]]) -> ChildOutput {
    let chunks: Vec<Vec<u8>> = chunks.iter().map(|chunk| chunk.to_vec()).collect();
    Box::pin(futures_util::stream::iter(
        chunks.into_iter().map(|chunk| Ok(chunk.into())),
    ))
}

#[test]
fn fragmented_eight_mebibyte_frame_inspects_each_supplied_byte_at_most_once() {
    const CHUNK: usize = 8 * 1024;
    const LIMIT: usize = 8 * 1024 * 1024;
    let supplied = Arc::new(AtomicUsize::new(0));
    let delivered = Arc::clone(&supplied);
    let mut remaining = LIMIT / CHUNK + 1;
    let mut yield_before_next = false;
    let output: ChildOutput = Box::pin(futures_util::stream::poll_fn(move |_| {
        if yield_before_next {
            yield_before_next = false;
            return Poll::Pending;
        }
        if remaining == 0 {
            return Poll::Ready(None);
        }
        remaining -= 1;
        yield_before_next = true;
        delivered.fetch_add(CHUNK, Ordering::Relaxed);
        Poll::Ready(Some(Ok(vec![b'x'; CHUNK].into())))
    }));
    let inspected = Arc::new(AtomicUsize::new(0));
    let framing = NewlineFraming {
        searched_bytes: 0,
        inspected_bytes: Arc::clone(&inspected),
    };
    let mut frames = FrameReader::new(output, framing);
    let mut read = Box::pin(frames.next_frame(LIMIT));
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    let mut pending_polls = 0;
    loop {
        let outcome = read.as_mut().poll(&mut context);
        let inspected = inspected.load(Ordering::Relaxed);
        let supplied = supplied.load(Ordering::Relaxed);
        assert!(
            inspected <= supplied,
            "newline search rescanned an inspected prefix: inspected={inspected}, supplied={supplied}"
        );
        match outcome {
            Poll::Pending => {
                pending_polls += 1;
                assert!(pending_polls <= LIMIT / CHUNK + 1);
            }
            Poll::Ready(result) => {
                assert_eq!(result, Err(FrameReadError::TooLarge));
                assert_eq!(supplied, LIMIT + CHUNK);
                break;
            }
        }
    }
}

#[test]
fn a_whole_newline_frame_over_the_limit_is_too_large_even_in_one_chunk() {
    let mut framing = NewlineFraming::new();
    let mut at_limit = b"12345678\n".to_vec();
    assert_eq!(framing.take(&mut at_limit, 8), Ok(Some(b"12345678".to_vec())));
    let mut over = b"123456789\n".to_vec();
    assert_eq!(framing.take(&mut over, 8), Err(FrameReadError::TooLarge));
}

#[test]
fn cancelled_frame_read_keeps_its_scan_position_and_resets_at_every_newline() {
    let release = Arc::new(AtomicBool::new(false));
    let ready = Arc::clone(&release);
    let mut chunk = 0;
    let output: ChildOutput = Box::pin(futures_util::stream::poll_fn(move |_| {
        let bytes = match chunk {
            0 => b"first\r".as_slice(),
            1 if ready.load(Ordering::Acquire) => b"\n\nsecond\r\nthird\n".as_slice(),
            1 => return Poll::Pending,
            _ => return Poll::Ready(None),
        };
        chunk += 1;
        Poll::Ready(Some(Ok(bytes.to_vec().into())))
    }));
    let inspected = Arc::new(AtomicUsize::new(0));
    let framing = NewlineFraming {
        searched_bytes: 0,
        inspected_bytes: Arc::clone(&inspected),
    };
    let mut frames = FrameReader::new(output, framing);
    {
        let mut read = Box::pin(frames.next_frame(4096));
        assert!(
            read.as_mut()
                .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
                .is_pending()
        );
    }
    assert_eq!(inspected.load(Ordering::Relaxed), b"first\r".len());
    release.store(true, Ordering::Release);
    assert_eq!(block_on(frames.next_frame(4096)).unwrap(), "first");
    assert_eq!(block_on(frames.next_frame(4096)).unwrap(), "second");
    assert_eq!(block_on(frames.next_frame(4096)).unwrap(), "third");
    assert_eq!(inspected.load(Ordering::Relaxed), b"first\r\n\nsecond\r\nthird\n".len());
}

#[test]
fn a_newline_stream_that_ends_between_frames_is_closed_and_partway_is_incomplete() {
    let mut clean = FrameReader::new(scripted(&[b"one\n"]), NewlineFraming::new());
    assert_eq!(block_on(clean.next_frame(64)).unwrap(), "one");
    assert_eq!(block_on(clean.next_frame(64)), Err(FrameReadError::Closed));
    assert!(clean.ended());

    let mut torn = FrameReader::new(scripted(&[b"one\ntw"]), NewlineFraming::new());
    assert_eq!(block_on(torn.next_frame(64)).unwrap(), "one");
    assert_eq!(block_on(torn.next_frame(64)), Err(FrameReadError::Incomplete));
}

#[test]
fn a_content_length_frame_split_anywhere_reads_as_the_same_body() {
    let wire = b"Content-Length: 17\r\n\r\n{\"jsonrpc\":\"2.0\"}Content-Length: 2\r\n\r\n{}";
    for split in 0..=wire.len() {
        let (head, tail) = wire.split_at(split);
        let mut frames = FrameReader::new(scripted(&[head, tail]), ContentLengthFraming::new());
        assert_eq!(
            block_on(frames.next_frame(1024)).unwrap(),
            "{\"jsonrpc\":\"2.0\"}",
            "split at {split}"
        );
        assert_eq!(block_on(frames.next_frame(1024)).unwrap(), "{}");
        assert_eq!(block_on(frames.next_frame(1024)), Err(FrameReadError::Closed));
    }
}

#[test]
fn a_content_length_header_is_read_without_regard_to_case_and_other_fields_are_ignored() {
    let wire: &[u8] = b"content-type: application/vscode-jsonrpc; charset=utf-8\r\nCONTENT-LENGTH:  2 \r\n\r\n{}";
    let mut frames = FrameReader::new(scripted(&[wire]), ContentLengthFraming::new());
    assert_eq!(block_on(frames.next_frame(1024)).unwrap(), "{}");
}

#[test]
fn an_announced_body_larger_than_the_limit_is_refused_before_it_is_read() {
    let mut frames = FrameReader::new(
        scripted(&[b"Content-Length: 100000\r\n\r\n"]),
        ContentLengthFraming::new(),
    );
    assert_eq!(block_on(frames.next_frame(1024)), Err(FrameReadError::TooLarge));
}

#[test]
fn a_header_that_cannot_say_where_the_body_ends_is_malformed() {
    for wire in [
        b"Content-Type: text\r\n\r\n{}".as_slice(),
        b"Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}".as_slice(),
        b"Content-Length: -2\r\n\r\n{}".as_slice(),
        b"Content-Length: 2x\r\n\r\n{}".as_slice(),
        b"no colon here\r\n\r\n{}".as_slice(),
    ] {
        let mut frames = FrameReader::new(scripted(&[wire]), ContentLengthFraming::new());
        assert_eq!(
            block_on(frames.next_frame(1024)),
            Err(FrameReadError::MalformedHeader),
            "{}",
            String::from_utf8_lossy(wire)
        );
    }
}

#[test]
fn a_header_that_never_ends_is_refused_once_it_outgrows_any_real_header() {
    let endless = vec![b'x'; MAX_HEADER_BYTES + 1];
    let mut frames = FrameReader::new(scripted(&[&endless]), ContentLengthFraming::new());
    assert_eq!(
        block_on(frames.next_frame(usize::MAX)),
        Err(FrameReadError::MalformedHeader)
    );
}

#[test]
fn a_content_length_stream_that_ends_inside_a_body_is_incomplete() {
    let mut frames = FrameReader::new(
        scripted(&[b"Content-Length: 10\r\n\r\n{}"]),
        ContentLengthFraming::new(),
    );
    assert_eq!(block_on(frames.next_frame(1024)), Err(FrameReadError::Incomplete));
}

#[test]
fn each_framing_encodes_the_body_the_way_its_reader_reads_it() {
    let body = "{\"id\":1}";
    let newline = NewlineFraming::new().encode(body);
    assert_eq!(newline.header, None);
    assert_eq!(newline.trailer, b"\n");

    let content_length = ContentLengthFraming::new().encode(body);
    assert_eq!(
        content_length.header.as_deref(),
        Some(b"Content-Length: 8\r\n\r\n".as_slice())
    );
    assert_eq!(content_length.trailer, b"");
}

/// Output that answers one chunk and then panics if polled past its end.
fn ending_once(chunk: &'static [u8]) -> ChildOutput {
    let mut polls = 0;
    Box::pin(futures_util::stream::poll_fn(move |_| {
        polls += 1;
        match polls {
            1 => Poll::Ready(Some(Ok(chunk.to_vec().into()))),
            2 => Poll::Ready(None),
            _ => panic!("the output was polled after it ended"),
        }
    }))
}

#[test]
fn a_reader_whose_output_ended_never_polls_it_again() {
    let mut frames = FrameReader::new(ending_once(b"whole\npart"), NewlineFraming::new());

    assert_eq!(block_on(frames.next_frame(1024)).unwrap(), "whole");
    assert_eq!(block_on(frames.next_frame(1024)), Err(FrameReadError::Incomplete));
    assert_eq!(block_on(frames.next_frame(1024)), Err(FrameReadError::Incomplete));
    block_on(frames.drain());
    assert_eq!(block_on(frames.next_frame(1024)), Err(FrameReadError::Incomplete));
}

#[test]
fn draining_keeps_none_of_what_it_reads() {
    let mut frames = FrameReader::new(scripted(&[b"partial", b" more", b" and more"]), NewlineFraming::new());

    block_on(frames.drain());

    assert!(frames.ended());
    assert!(frames.buffer.is_empty());
}
