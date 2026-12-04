use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_types::{ArtifactHandle, CommandOutputReplay};

use super::memory_store::MemoryStore;
use super::{
    Capture, CapturePolicy, FRAME_HEADER_BYTES, MAX_PUBLIC_HANDLE_BYTES, ModelHandleNoticeError, REPLAY_MAGIC,
    ReplayError, SPOOL_SUFFIX, SpoolReader, append_model_handle_notice, canonicalize_framed_bytes, frames,
};
use crate::command_output::Stream;

fn store() -> Arc<MemoryStore> {
    Arc::new(MemoryStore::default())
}

fn record(capture: &mut Capture, writes: &[(Stream, &str)]) {
    block_on(async {
        for (stream, text) in writes {
            capture.append_accepted(*stream, text.as_bytes()).await;
        }
    });
}

const WRITES: [(Stream, &str); 3] = [(Stream::Stdout, "A"), (Stream::Stderr, "B\n"), (Stream::Stdout, "C\n")];

#[test]
fn a_capture_that_spills_keeps_the_order_its_callbacks_arrived_in() {
    let store = store();
    let mut capture = Capture::new(20, Some(Arc::new(Arc::clone(&store))));
    record(&mut capture, &WRITES);

    let replay = block_on(capture.retain()).expect("a capture that recorded output");
    let CommandOutputReplay::Available(descriptor) = replay else {
        panic!("the store accepted every write");
    };

    let read = block_on(async {
        let mut reader = SpoolReader::open(&Arc::clone(&store), &descriptor)
            .await
            .expect("the spool the capture just wrote");
        let mut frames = Vec::new();
        while let Some(frame) = reader.next().await.expect("a well formed spool") {
            frames.push((frame.stream, String::from_utf8(frame.payload).expect("utf8")));
        }
        frames
    });

    assert_eq!(
        read,
        vec![
            (Stream::Stdout, "A".to_owned()),
            (Stream::Stderr, "B\n".to_owned()),
            (Stream::Stdout, "C\n".to_owned()),
        ]
    );
}

#[test]
fn a_sealed_spool_is_named_after_the_bytes_it_holds() {
    let store = store();
    let mut capture = Capture::new(20, Some(Arc::new(Arc::clone(&store))));
    record(&mut capture, &WRITES);
    block_on(capture.seal());

    let names = store.names();
    assert_eq!(names.len(), 1);
    let handle = ArtifactHandle::new(names[0].clone(), SPOOL_SUFFIX).expect("a .bin handle");
    let digest = trogonai_harness_types::ContentHash::of(&store.bytes(&names[0]).expect("the spool"));
    assert!(handle.matches_digest(&digest));
}

#[test]
fn a_capture_that_fits_never_touches_the_store() {
    let store = store();
    let mut capture = Capture::new(4096, Some(Arc::new(Arc::clone(&store))));
    record(&mut capture, &WRITES);
    block_on(capture.seal());
    assert!(store.names().is_empty());

    let output = block_on(capture.canonicalize_for_comparison())
        .expect("bytes the capture wrote itself")
        .expect("a capture that is still holding its bytes");
    let texts: Vec<&str> = output.records().iter().map(|record| record.text.as_str()).collect();
    assert_eq!(
        texts,
        vec!["AC", "B"],
        "the unterminated stdout record stays open across the stderr one"
    );
}

#[test]
fn a_capture_with_nowhere_to_spill_degrades_instead_of_failing_the_command() {
    let mut capture = Capture::new(20, None);
    record(&mut capture, &WRITES);

    assert_eq!(
        capture.degradation(),
        Some(&ReplayError::StoreUnavailable),
        "the second write is the one that does not fit"
    );
    assert!(capture.has_output());
    assert_eq!(block_on(capture.retain()), Some(CommandOutputReplay::Unavailable));
}

#[test]
fn a_capture_that_wrote_nothing_has_nothing_to_replay() {
    let mut capture = Capture::new(4096, None);
    assert_eq!(block_on(capture.retain()), None);
    assert!(!capture.has_output());
}

#[test]
fn framed_bytes_that_do_not_begin_with_the_header_are_not_framed_bytes() {
    assert_eq!(frames(b"not-a-replay").unwrap_err(), ReplayError::InvalidHeader);
    assert_eq!(frames(b"TROGONAIRPLY0").unwrap_err(), ReplayError::InvalidHeader);
}

#[test]
fn a_frame_that_runs_past_the_end_is_refused_rather_than_shortened() {
    let mut bytes = REPLAY_MAGIC.to_vec();
    bytes.push(0);
    bytes.extend_from_slice(&99_u64.to_le_bytes());
    bytes.extend_from_slice(b"short");

    let error = frames(&bytes)
        .expect("the header is intact")
        .next()
        .expect("one frame is claimed")
        .unwrap_err();
    assert_eq!(error, ReplayError::TruncatedFrame);
}

#[test]
fn a_frame_naming_a_stream_that_does_not_exist_is_refused() {
    let mut bytes = REPLAY_MAGIC.to_vec();
    bytes.push(7);
    bytes.extend_from_slice(&1_u64.to_le_bytes());
    bytes.push(b'x');
    assert_eq!(bytes.len(), REPLAY_MAGIC.len() + FRAME_HEADER_BYTES + 1);

    let error = frames(&bytes)
        .expect("the header is intact")
        .next()
        .expect("one frame is claimed")
        .unwrap_err();
    assert_eq!(error, ReplayError::InvalidStream);
}

#[test]
fn model_handle_notices_append_the_public_handle_and_reserve_space() {
    let notice = append_model_handle_notice("stdout only", "replay-abc123").expect("handle fits");
    assert!(notice.starts_with("stdout only\n<command_output_handle>replay-abc123"));
    assert!(notice.contains("read_tool_result with this handle."));
    assert_eq!(
        append_model_handle_notice("stdout only", &"x".repeat(MAX_PUBLIC_HANDLE_BYTES + 1)),
        Err(ModelHandleNoticeError::InvalidReplayHandle)
    );
}

#[test]
fn required_command_replay_reports_unavailable_backing_instead_of_dropping_output() {
    let mut capture = Capture::new(0, None);
    assert_eq!(
        block_on(capture.append_accepted_required(Stream::Stdout, b"required\n")),
        Err(ReplayError::CaptureFailed)
    );
    assert_eq!(
        block_on(capture.append_accepted_required(Stream::Stderr, b"still required\n")),
        Err(ReplayError::CaptureFailed)
    );
}

#[test]
fn capture_policy_is_set_before_recording_and_read_back() {
    let mut capture = Capture::new(4096, None);
    capture.set_policy_before_capture(CapturePolicy::Required);
    assert_eq!(capture.policy(), CapturePolicy::Required);
}

#[test]
fn replaying_more_than_the_caller_allowed_is_refused_rather_than_truncated() {
    let mut capture = Capture::new(4096, None);
    record(&mut capture, &WRITES);
    block_on(capture.seal());

    let mut framed = REPLAY_MAGIC.to_vec();
    for (stream, text) in WRITES {
        framed.push(match stream {
            Stream::Stdout => 0,
            Stream::Stderr => 1,
        });
        framed.extend_from_slice(&(text.len() as u64).to_le_bytes());
        framed.extend_from_slice(text.as_bytes());
    }

    assert!(canonicalize_framed_bytes(&framed, 5).is_ok());
    assert_eq!(
        canonicalize_framed_bytes(&framed, 3).unwrap_err(),
        ReplayError::ComparisonTooLarge
    );
}
