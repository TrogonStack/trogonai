use trogonai_harness_types::history::{CancellationOrigin, InterruptedTerminalReason};

use super::*;
use crate::canonical_checkpoint::{frame_parses, is_read_projection_frame};
use crate::conversation_event::{
    ConversationAssistant, ConversationEvent, ConversationInterruption, ConversationTurnCompleted, ConversationUser,
    decode_conversation_envelope, encode_conversation_frame,
};
use crate::conversation_frame::CONVERSATION_SCHEMA_VERSION;
use crate::conversation_replay::{load_projected_conversation_archive_in, replay_projected_history_scanned};

fn frame_of(seq: u64, event: ConversationEvent) -> String {
    encode_conversation_frame(&ConversationEnvelope {
        compatibility_usage_totals: None,
        schema_version: CONVERSATION_SCHEMA_VERSION,
        seq,
        timestamp_ms: 1,
        event,
    })
    .expect("a frame")
}

fn frame(seq: u64) -> String {
    frame_of(
        seq,
        ConversationEvent::Interrupted(ConversationInterruption {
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
    )
}

/// A log of two finished turns.
fn turns() -> String {
    let mut text = String::new();
    for turn in 0..2 {
        let events = [
            ConversationEvent::User(ConversationUser {
                text: format!("question {turn}"),
                images: Vec::new(),
                work_id: None,
                message_id: None,
                operations: Vec::new(),
            }),
            ConversationEvent::Assistant(ConversationAssistant {
                text: format!("answer {turn}"),
                provider_replay: None,
                standalone_response: false,
            }),
            ConversationEvent::TurnCompleted(ConversationTurnCompleted {
                definition: None,
                files: Vec::new(),
                turn_summary: None,
            }),
        ];
        for (seq, event) in (turn * 3 + 1..).zip(events) {
            text.push_str(&frame_of(seq, event));
        }
    }
    text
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

#[test]
fn a_frame_moved_out_is_the_frame_and_is_no_longer_held() {
    let text = log();
    let mut frames = LogFrames::decode(&text);
    for line in text.split_inclusive('\n') {
        assert!(frames.held(line).is_some());
        assert_eq!(
            frames.owned_envelope(line, FrameUse::Shared),
            decode_conversation_envelope(line)
        );
        assert!(frames.held(line).is_some(), "another reader still needs it");
        let before = frame_parses();
        let moved = frames.owned_envelope(line, FrameUse::Last);
        assert_eq!(frame_parses(), before, "it was already decoded");
        assert_eq!(moved, decode_conversation_envelope(line));
        assert!(frames.held(line).is_none(), "the last reader took it");
    }
    for slice in slices(&text) {
        assert_eq!(
            frames.envelope(slice).map(Cow::into_owned),
            decode_conversation_envelope(slice),
            "{slice:?}"
        );
        assert_eq!(frames.read_projection(slice), is_read_projection_frame(slice));
    }
}

#[test]
fn a_cut_line_leaves_the_whole_one_held() {
    let text = log();
    let mut frames = LogFrames::decode(&text);
    let line = text.split_inclusive('\n').next().expect("a line");
    let cut = &line[..line.len() - 1];
    assert_eq!(
        frames.owned_envelope(cut, FrameUse::Last),
        decode_conversation_envelope(cut)
    );
    assert!(frames.held(line).is_some());
}

#[test]
fn a_replay_leaves_the_frames_for_the_archive_which_moves_them_out() {
    let text = turns();
    let length = text.len() as u64;
    let held = |frames: &LogFrames<'_>| {
        text.split_inclusive('\n')
            .filter(|line| frames.held(line).is_some())
            .count()
    };
    let mut frames = LogFrames::decode(&text);
    let before = frame_parses();

    let (replayed, _, _) =
        replay_projected_history_scanned(&mut frames, &text, length, None, false, FrameUse::Shared).expect("a history");
    assert_eq!(replayed.turns.len(), 2);
    assert_eq!(held(&frames), 6, "the archive still needs them");

    let archive = load_projected_conversation_archive_in(&mut frames, &text, length, false).expect("an archive");
    assert_eq!(archive.turns, replayed.turns);
    assert_eq!(held(&frames), 0, "the archive is the last reader");
    assert_eq!(frame_parses(), before, "neither read decoded a line again");
}

#[test]
fn a_replay_no_archive_follows_moves_the_frames_out() {
    let text = turns();
    let mut frames = LogFrames::decode(&text);
    let before = frame_parses();
    let (replayed, _, _) =
        replay_projected_history_scanned(&mut frames, &text, text.len() as u64, None, false, FrameUse::Last)
            .expect("a history");
    assert_eq!(replayed.turns.len(), 2);
    assert_eq!(frame_parses(), before, "no line was decoded again");
    assert!(text.split_inclusive('\n').all(|line| frames.held(line).is_none()));
}
