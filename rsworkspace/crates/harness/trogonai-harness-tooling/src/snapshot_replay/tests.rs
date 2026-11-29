use futures_executor::block_on;
use futures_util::StreamExt;
use trogonai_harness_host::memory::ScriptedPipeline;
use trogonai_harness_host::{Command, ExitStatus};
use trogonai_harness_permissions::shell_snapshot::{NONCE_BYTES, SnapshotNonce};

use super::*;

fn wrote(stream: PipelineStream, bytes: &[u8]) -> PipelineEvent {
    PipelineEvent::Wrote {
        stage: 0,
        stream,
        bytes: bytes.to_vec(),
    }
}

fn collect(spawn: &ReplaySpawn<'_>) -> (Vec<u8>, Vec<u8>) {
    let mut events = block_on(spawn.start(Pipeline::of(vec![Command::new("sh")]))).expect("starts");
    let (mut out, mut err) = (Vec::new(), Vec::new());
    while let Some(Ok(event)) = block_on(events.next()) {
        if let PipelineEvent::Wrote { stream, bytes, .. } = event {
            match stream {
                PipelineStream::Stdout => out.extend(bytes),
                PipelineStream::Stderr => err.extend(bytes),
            }
        }
    }
    (out, err)
}

#[test]
fn replay_noise_is_dropped_and_command_output_passes_verbatim() {
    let marker = CommandStartMarker::new(&SnapshotNonce::from_bytes([3; NONCE_BYTES]));
    let m = marker.as_bytes();
    let (head, tail) = m.split_at(5);
    let inner = ScriptedPipeline::answering(vec![
        wrote(PipelineStream::Stdout, b"replay noise"),
        wrote(PipelineStream::Stdout, head),
        wrote(
            PipelineStream::Stdout,
            &[tail, b"out\x1etrogonai-command-start:00\x1e"].concat(),
        ),
        wrote(PipelineStream::Stderr, &[b"warn".as_slice(), m, b"err"].concat()),
        PipelineEvent::Ended {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: ExitStatus::Code(0),
        },
    ]);
    let environment = BTreeMap::from([("TOKEN".to_owned(), "v".to_owned())]);
    let spawn = ReplaySpawn::new(&inner, &environment, &marker);
    let (out, err) = collect(&spawn);
    assert_eq!(out, b"out\x1etrogonai-command-start:00\x1e");
    assert_eq!(err, b"err");
    assert!(spawn.command_started());
    let stage = &inner.started()[0][0];
    assert_eq!(stage.parent_environment, ParentEnvironment::Cleared);
    assert_eq!(stage.env.get("TOKEN").map(String::as_str), Some("v"));
}

#[test]
fn a_stage_s_own_variables_win_over_the_captured_environment() {
    let marker = CommandStartMarker::new(&SnapshotNonce::from_bytes([5; NONCE_BYTES]));
    let inner = ScriptedPipeline::answering(vec![PipelineEvent::Ended {
        completeness: trogonai_harness_host::OutputCompleteness::Complete,
        status: ExitStatus::Code(0),
    }]);
    let captured = BTreeMap::from([
        ("AI_AGENT".to_owned(), "other-agent".to_owned()),
        ("TOKEN".to_owned(), "v".to_owned()),
    ]);
    let spawn = ReplaySpawn::new(&inner, &captured, &marker);
    let mut stage = Command::new("sh");
    stage.env.insert("AI_AGENT".to_owned(), "trogonai-agent".to_owned());

    let _events = block_on(spawn.start(Pipeline::of(vec![stage]))).expect("starts");

    let stage = &inner.started()[0][0];
    assert_eq!(stage.env.get("AI_AGENT").map(String::as_str), Some("trogonai-agent"));
    assert_eq!(stage.env.get("TOKEN").map(String::as_str), Some("v"));
    assert_eq!(captured.get("AI_AGENT").map(String::as_str), Some("other-agent"));
}

#[test]
fn a_shell_that_never_reached_the_command_shows_nothing_and_says_so() {
    let marker = CommandStartMarker::new(&SnapshotNonce::from_bytes([4; NONCE_BYTES]));
    let inner = ScriptedPipeline::answering(vec![
        wrote(PipelineStream::Stdout, &vec![b'x'; MAX_HELD_BYTES * 2]),
        wrote(PipelineStream::Stderr, b"parse error"),
        PipelineEvent::Ended {
            completeness: trogonai_harness_host::OutputCompleteness::Complete,
            status: ExitStatus::Code(1),
        },
    ]);
    let spawn = ReplaySpawn::new(&inner, &BTreeMap::new(), &marker);
    let (out, err) = collect(&spawn);
    assert!(out.is_empty() && err.is_empty());
    assert!(!spawn.command_started());
}

#[test]
fn a_marker_only_on_standard_error_is_not_proof_of_a_start() {
    let marker = CommandStartMarker::new(&SnapshotNonce::from_bytes([5; NONCE_BYTES]));
    let inner = ScriptedPipeline::answering(vec![wrote(PipelineStream::Stderr, marker.as_bytes())]);
    let spawn = ReplaySpawn::new(&inner, &BTreeMap::new(), &marker);
    collect(&spawn);
    assert!(!spawn.command_started());
}
