use trogonai_harness_types::history::{CancellationOrigin, InterruptedTerminalReason};

use super::*;
use crate::canonical_checkpoint::{frame_parses, is_read_projection_frame};
use crate::conversation_event::{
    ConversationEvent, ConversationInterruption, decode_conversation_envelope, encode_conversation_frame,
};
use crate::conversation_frame::CONVERSATION_SCHEMA_VERSION;

fn frame(seq: u64) -> String {
    encode_conversation_frame(&ConversationEnvelope {
        compatibility_usage_totals: None,
        schema_version: CONVERSATION_SCHEMA_VERSION,
        seq,
        timestamp_ms: 1,
        event: ConversationEvent::Interrupted(ConversationInterruption {
            definition: None,
            reason: InterruptedTerminalReason::Cancelled,
            partial_text: None,
            command_replay_ref: None,
            command_replay_bytes: None,
            command_artifact_ref: None,
            files: Vec::new(),
            turn_summary: None,
            cancellation_origin: CancellationOrigin::Turn,
        }),
    })
    .expect("a frame")
}

/// Two frames, a line that is no frame, and a frame torn before its newline.
fn log() -> String {
    let torn = frame(3);
    format!("{}{}not json\n{}", frame(1), frame(2), torn.trim_end_matches('\n'))
}

/// Every slice a reader may look up: each whole line, each line cut one byte
/// short, and each line's payload without its newline.
fn slices(text: &str) -> Vec<&str> {
    let mut slices = Vec::new();
    for line in text.split_inclusive('\n') {
        slices.push(line);
        slices.push(&line[..line.len() - 1]);
        slices.push(line.trim_end_matches('\n'));
    }
    slices
}

#[test]
fn every_lookup_answers_as_a_fresh_decode_would() {
    let text = log();
    for frames in [LogFrames::decode(&text), LogFrames::lazy(&text)] {
        for slice in slices(&text) {
            assert_eq!(
                frames.envelope(slice).map(Cow::into_owned),
                decode_conversation_envelope(slice),
                "{slice:?}"
            );
            assert_eq!(
                frames.read_projection(slice),
                is_read_projection_frame(slice),
                "{slice:?}"
            );
            assert_eq!(
                frames.facts(slice).map(|facts| facts.envelope.clone()),
                decode_conversation_envelope(slice),
                "{slice:?}"
            );
        }
    }
}

#[test]
fn a_whole_line_is_parsed_once_however_often_it_is_looked_up() {
    let text = log();
    let lines = text.split_inclusive('\n').count() as u64;
    let before = frame_parses();
    let frames = LogFrames::decode(&text);
    for _ in 0..3 {
        for line in text.split_inclusive('\n') {
            let _ = frames.envelope(line);
            let _ = frames.facts(line);
            let _ = frames.read_projection(line.trim_end_matches('\n'));
        }
    }
    assert_eq!(frame_parses() - before, lines);
}

#[test]
fn text_from_elsewhere_is_decoded_on_the_spot() {
    let text = log();
    let frames = LogFrames::decode(&text);
    let copy = frame(1);
    let before = frame_parses();
    assert_eq!(
        frames.envelope(&copy).map(Cow::into_owned),
        decode_conversation_envelope(&copy)
    );
    assert_eq!(
        frame_parses() - before,
        2,
        "the lookup and the check each parsed the copy"
    );
}
