use std::io::Cursor;
use std::sync::mpsc::sync_channel;

use trogon_sandbox_wasmkernel_protocol::FrameError;

use super::*;

mod constants;

use constants::{HELLO, SAVE};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn forwarded(messages: &[WorkerMessage], room: usize) -> Result<(Result<(), HostError>, usize), FrameError> {
    let mut stream = Vec::new();
    for message in messages {
        Frame::new(message.clone(), Vec::new())?.write_to(&mut stream)?;
    }
    let (sender, receiver) = sync_channel(room);
    let end = forward(&mut Cursor::new(stream), &sender);
    Ok((end, receiver.try_iter().count()))
}

#[test]
fn messages_after_hello_are_queued_until_the_worker_leaves() -> TestResult {
    assert!(matches!(forwarded(&[HELLO, SAVE, SAVE], 2)?, (Ok(()), 2)));
    assert!(matches!(forwarded(&[], 2)?, (Ok(()), 0)));
    Ok(())
}

#[test]
fn a_worker_of_another_version_is_refused() -> TestResult {
    let version = ProtocolVersion::new(2);
    let (end, queued) = forwarded(&[WorkerMessage::Hello { version }, SAVE], 2)?;
    let Err(e) = end else {
        return Err("accepted".into());
    };
    assert_eq!((e.code(), queued), (ErrorCode::VersionMismatch, 0));
    Ok(())
}

#[test]
fn a_worker_out_of_turn_is_refused() -> TestResult {
    for (messages, room) in [
        (vec![SAVE], 1),
        (vec![HELLO, HELLO], 1),
        // The reader must not wait for room, or it would miss the end of stdin.
        (vec![HELLO, SAVE, SAVE], 1),
    ] {
        let (end, _) = forwarded(&messages, room)?;
        assert_eq!(end.map_err(|e| e.code()), Err(ErrorCode::Protocol), "{messages:?}");
    }
    Ok(())
}
