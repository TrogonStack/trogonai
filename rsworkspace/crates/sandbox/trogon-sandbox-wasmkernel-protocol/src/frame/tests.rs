use std::collections::BTreeMap;
use std::io::Cursor;
use std::time::Duration;

use trogon_sandbox_contract::{Digest, EnvVarName, OutputStream, OutputTruncation};

use super::*;
use crate::{
    Capacities, Command, Env, ErrorCode, Exit, Exited, GuestPath, HostMessage, Opened, OutputLimit, ProtocolVersion,
    RequestId, RunRequest, TimeLimit, Who, WorkerMessage,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn raw(message: &str, payload: &[u8]) -> Vec<u8> {
    let mut bytes = (message.len() as u32).to_le_bytes().to_vec();
    bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    bytes.extend_from_slice(message.as_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

fn read<M: PayloadCarrier + DeserializeOwned>(bytes: Vec<u8>) -> Result<Option<Frame<M>>, FrameError> {
    Frame::read_from(&mut Cursor::new(bytes))
}

fn run() -> Result<RunRequest, Box<dyn std::error::Error>> {
    Ok(RunRequest {
        id: RequestId::new(7),
        command: Command::new(["printf", "it's $x\n", "-n", ""])?,
        cwd: Some(GuestPath::new("/tmp/a b")?),
        env: Env::new(BTreeMap::from([(EnvVarName::new("TOKEN")?, "hunter2".into())]))?,
        who: Who::User,
        time_limit_ms: TimeLimit::new(Duration::from_secs(900))?,
        max_output_bytes: Some(OutputLimit::new(10)),
    })
}

#[test]
fn every_message_survives_the_stream_and_frames_do_not_run_together() -> TestResult {
    let id = RequestId::new(1);
    let path = GuestPath::new("notes.txt")?;
    let from_worker = [
        (
            WorkerMessage::Hello {
                version: ProtocolVersion::CURRENT,
            },
            vec![],
        ),
        (WorkerMessage::Run(run()?), b"stdin\0\xff".to_vec()),
        (WorkerMessage::Kill { id }, vec![]),
        (
            WorkerMessage::ReadFile {
                id,
                path: path.clone(),
                who: Who::Root,
            },
            vec![],
        ),
        (
            WorkerMessage::WriteFile {
                id,
                path,
                who: Who::User,
            },
            vec![0, 255],
        ),
        (WorkerMessage::Save { id }, vec![]),
    ];
    let from_host = [
        (
            HostMessage::Hello {
                version: ProtocolVersion::CURRENT,
            },
            vec![],
        ),
        (
            HostMessage::Ready {
                opened: Opened::Restored,
                capacities: Capacities {
                    cpus: 2,
                    memory_mib: 512,
                    max_running_per_sandbox: 4,
                    max_time_limit_ms: TimeLimit::new(Duration::from_secs(1))?,
                    max_output_bytes: OutputLimit::new(1),
                    max_file_bytes: 1,
                },
            },
            vec![],
        ),
        (HostMessage::Started { id, pid: 128 }, vec![]),
        (
            HostMessage::Output {
                id,
                stream: OutputStream::Stderr,
            },
            b"oops".to_vec(),
        ),
        (
            HostMessage::Exited(Exited {
                id,
                exit: Exit::Signal(9),
                stdout_truncated: OutputTruncation::Truncated,
                stderr_truncated: OutputTruncation::Complete,
            }),
            vec![],
        ),
        (HostMessage::File { id }, vec![1; 70_000]),
        (HostMessage::Written { id }, vec![]),
        (
            HostMessage::Saved {
                id,
                file: "/state/save".into(),
                sha256: Digest::from_sha256([3; 32]),
                bytes: 9,
            },
            vec![],
        ),
        (
            HostMessage::Error {
                id: None,
                code: ErrorCode::Protocol,
                message: "no".into(),
            },
            vec![],
        ),
    ];

    let mut stream = Vec::new();
    for (message, payload) in from_worker.clone() {
        Frame::new(message, payload)?.write_to(&mut stream)?;
    }
    let mut reader = Cursor::new(stream);
    for sent in from_worker {
        assert_eq!(Frame::read_from(&mut reader)?.map(Frame::into_parts), Some(sent));
    }
    assert!(Frame::<WorkerMessage>::read_from(&mut reader)?.is_none());

    let mut stream = Vec::new();
    for (message, payload) in from_host.clone() {
        Frame::new(message, payload)?.write_to(&mut stream)?;
    }
    let mut reader = Cursor::new(stream);
    for sent in from_host {
        assert_eq!(Frame::read_from(&mut reader)?.map(Frame::into_parts), Some(sent));
    }
    Ok(())
}

#[test]
fn the_wire_form_is_stable() -> TestResult {
    let read: Option<Frame<WorkerMessage>> = read(raw(
        r#"{"type":"run","id":7,"command":["true"],"who":"root","time_limit_ms":5}"#,
        b"in",
    ))?;
    let expected = RunRequest {
        id: RequestId::new(7),
        command: Command::new(["true"])?,
        cwd: None,
        env: Env::default(),
        who: Who::Root,
        time_limit_ms: TimeLimit::new(Duration::from_millis(5))?,
        max_output_bytes: None,
    };
    assert_eq!(
        read.map(Frame::into_parts),
        Some((WorkerMessage::Run(expected), b"in".to_vec()))
    );
    let exited = HostMessage::Exited(Exited {
        id: RequestId::new(7),
        exit: Exit::Status(3),
        stdout_truncated: OutputTruncation::Complete,
        stderr_truncated: OutputTruncation::Truncated,
    });
    assert_eq!(
        Frame::new(exited, vec![])?.encode()?,
        raw(
            r#"{"type":"exited","id":7,"exit":{"status":3},"stdout_truncated":false,"stderr_truncated":true}"#,
            b""
        )
    );
    Ok(())
}

#[test]
fn messages_outside_the_protocol_are_refused() {
    for message in [
        r#"{"type":"hello","version":1,"extra":1}"#,
        r#"{"type":"kill","id":1,"signal":9}"#,
        r#"{"type":"run","id":1,"command":["true"],"who":"root","time_limit_ms":5,"tty":true}"#,
        r#"{"type":"run","id":1,"command":[],"who":"root","time_limit_ms":5}"#,
        r#"{"type":"run","id":1,"command":[""],"who":"root","time_limit_ms":5}"#,
        r#"{"type":"run","id":1,"command":["a\u0000b"],"who":"root","time_limit_ms":5}"#,
        r#"{"type":"run","id":1,"command":["true"],"who":"root","time_limit_ms":0}"#,
        r#"{"type":"run","id":1,"command":["true"],"who":"nobody","time_limit_ms":5}"#,
        r#"{"type":"run","id":1,"command":["true"],"env":{"A-B":"1"},"who":"root","time_limit_ms":5}"#,
        r#"{"type":"run","id":1,"command":["true"],"env":{"A":"\u0000"},"who":"root","time_limit_ms":5}"#,
        r#"{"type":"read_file","id":1,"path":"","who":"root"}"#,
        r#"{"type":"read_file","id":1,"path":"a\u0000","who":"root"}"#,
        r#"{"type":"fork","id":1}"#,
        r#"{"id":1}"#,
        "",
    ] {
        let read = read::<WorkerMessage>(raw(message, b""));
        assert!(matches!(read, Err(FrameError::Message { .. })), "{message}: {read:?}");
    }
}

#[test]
fn a_payload_behind_a_message_without_one_is_refused() {
    let read = read::<WorkerMessage>(raw(r#"{"type":"save","id":1}"#, b"x"));
    assert!(matches!(read, Err(FrameError::UnexpectedPayload)), "{read:?}");
}

#[test]
fn an_oversized_frame_is_refused_from_its_prefix_alone() {
    let prefix = |message: usize, payload: usize| {
        let mut bytes = (message as u32).to_le_bytes().to_vec();
        bytes.extend_from_slice(&(payload as u32).to_le_bytes());
        bytes
    };
    let long_message = read::<WorkerMessage>(prefix(FramePrefix::MAX_MESSAGE_BYTES + 1, 0));
    assert!(
        matches!(long_message, Err(FrameError::MessageTooLong(_))),
        "{long_message:?}"
    );
    let long_payload = read::<WorkerMessage>(prefix(1, FramePrefix::MAX_PAYLOAD_BYTES + 1));
    assert!(
        matches!(long_payload, Err(FrameError::PayloadTooLong(_))),
        "{long_payload:?}"
    );
}

#[test]
fn a_frame_too_big_to_read_is_not_written() -> TestResult {
    let file = HostMessage::File { id: RequestId::new(1) };
    let mut stream = Vec::new();
    let written = Frame::new(file, vec![0; FramePrefix::MAX_PAYLOAD_BYTES + 1])?.write_to(&mut stream);
    assert!(matches!(written, Err(FrameError::PayloadTooLong(_))), "{written:?}");
    assert!(stream.is_empty());
    Ok(())
}

#[test]
fn a_stream_that_ends_inside_a_frame_is_an_error_and_not_a_clean_end() {
    let whole = raw(r#"{"type":"kill","id":1}"#, b"");
    for cut in 1..whole.len() {
        let read = read::<WorkerMessage>(whole[..cut].to_vec());
        assert!(matches!(read, Err(FrameError::CutShort)), "{cut}: {read:?}");
    }
}

#[test]
fn neither_debug_nor_an_error_shows_secrets() -> TestResult {
    let frame = Frame::new(WorkerMessage::Run(run()?), b"stdin-secret".to_vec())?;
    let shown = format!("{frame:?}");
    assert!(
        !shown.contains("hunter2") && !shown.contains("it's") && !shown.contains("stdin-secret"),
        "{shown}"
    );
    let bad = r#"{"type":"run","id":1,"command":["true"],"who":"hunter2","time_limit_ms":5}"#;
    let Err(error) = read::<WorkerMessage>(raw(bad, b"")) else {
        return Err("the message was accepted".into());
    };
    assert!(!format!("{error} {error:?}").contains("hunter2"), "{error:?}");
    Ok(())
}
