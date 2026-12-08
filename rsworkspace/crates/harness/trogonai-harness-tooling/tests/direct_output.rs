#![allow(clippy::expect_used)]

//! What a command without a terminal accumulates, and what it hands out as it
//! runs.

use trogonai_harness_tooling::command_output::Stream;
use trogonai_harness_tooling::direct_output::{
    CHUNK_EMIT_THRESHOLD_BYTES, CallbackProjection, DirectOutput, LiveChunk,
};

fn watched(chunks: &[LiveChunk]) -> Vec<(Stream, String)> {
    chunks
        .iter()
        .map(|chunk| {
            (
                chunk.stream,
                String::from_utf8(chunk.bytes.clone()).expect("a chunk of text"),
            )
        })
        .collect()
}

#[test]
fn a_finished_line_is_handed_over_and_a_partial_one_waits() {
    let mut output = DirectOutput::new(CallbackProjection::ModelSafe);

    let first = output.append(Stream::Stdout, b"one\ntw", "one\ntw");
    assert_eq!(watched(&first.watched), vec![(Stream::Stdout, "one\n".into())]);

    let second = output.append(Stream::Stdout, b"o\n", "o\n");
    assert_eq!(watched(&second.watched), vec![(Stream::Stdout, "two\n".into())]);
}

#[test]
fn two_lines_in_one_read_are_two_chunks() {
    let mut output = DirectOutput::new(CallbackProjection::ModelSafe);

    let delivery = output.append(Stream::Stderr, b"a\nb\nc", "a\nb\nc");

    assert_eq!(
        watched(&delivery.watched),
        vec![(Stream::Stderr, "a\n".into()), (Stream::Stderr, "b\n".into())]
    );
}

#[test]
fn the_tail_of_a_stream_is_handed_over_when_the_stream_ends() {
    let mut output = DirectOutput::new(CallbackProjection::ModelSafe);
    output.append(Stream::Stdout, b"out", "out");
    output.append(Stream::Stderr, b"err", "err");

    assert_eq!(
        watched(&output.finish()),
        vec![(Stream::Stdout, "out".into()), (Stream::Stderr, "err".into())]
    );
}

#[test]
fn a_stream_that_ended_on_a_newline_has_nothing_left_to_hand_over() {
    let mut output = DirectOutput::new(CallbackProjection::ModelSafe);
    output.append(Stream::Stdout, b"done\n", "done\n");

    assert!(output.finish().is_empty());
}

#[test]
fn a_long_run_without_a_newline_is_not_held_until_the_command_exits() {
    let mut output = DirectOutput::new(CallbackProjection::ModelSafe);
    let bar = "#".repeat(CHUNK_EMIT_THRESHOLD_BYTES);

    let delivery = output.append(Stream::Stdout, bar.as_bytes(), &bar);

    assert_eq!(watched(&delivery.watched), vec![(Stream::Stdout, bar)]);
    assert!(output.finish().is_empty());
}

#[test]
fn a_run_one_byte_short_of_the_threshold_still_waits() {
    let mut output = DirectOutput::new(CallbackProjection::ModelSafe);
    let bar = "#".repeat(CHUNK_EMIT_THRESHOLD_BYTES - 1);

    let delivery = output.append(Stream::Stdout, bar.as_bytes(), &bar);

    assert!(delivery.watched.is_empty());
    assert_eq!(watched(&output.finish()), vec![(Stream::Stdout, bar)]);
}

#[test]
fn a_watcher_recording_the_run_is_handed_what_the_command_wrote() {
    let mut output = DirectOutput::new(CallbackProjection::Raw);

    let delivery = output.append(Stream::Stdout, b"\x07ring\n", "\\x07ring\n");

    assert_eq!(watched(&delivery.watched), vec![(Stream::Stdout, "\u{7}ring\n".into())]);
    assert_eq!(output.stdout(), "\\x07ring\n");
}

#[test]
fn a_watcher_displaying_the_run_is_handed_what_no_terminal_obeys() {
    let mut output = DirectOutput::new(CallbackProjection::ModelSafe);

    let delivery = output.append(Stream::Stdout, b"\x07ring\n", "\\x07ring\n");

    assert_eq!(watched(&delivery.watched), vec![(Stream::Stdout, "\\x07ring\n".into())]);
}

#[test]
fn every_admitted_byte_reaches_a_recorder_before_any_line_completes() {
    let mut output = DirectOutput::new(CallbackProjection::ModelSafe);

    let delivery = output.append(Stream::Stderr, b"partial", "partial");

    assert_eq!(
        delivery.accepted,
        Some(LiveChunk {
            stream: Stream::Stderr,
            bytes: b"partial".to_vec()
        })
    );
    assert!(delivery.watched.is_empty());
}

#[test]
fn the_tail_a_projector_held_back_is_not_a_byte_the_command_wrote() {
    let mut output = DirectOutput::new(CallbackProjection::ModelSafe);

    let delivery = output.append(Stream::Stdout, b"", "\\xff");

    assert_eq!(delivery.accepted, None);
    assert_eq!(output.stdout(), "\\xff");
    assert_eq!(output.stdout_bytes(), 0);
}

#[test]
fn the_two_streams_are_counted_and_kept_apart() {
    let mut output = DirectOutput::new(CallbackProjection::ModelSafe);
    output.append(Stream::Stdout, b"out\n", "out\n");
    output.append(Stream::Stderr, b"error!\n", "error!\n");

    assert_eq!(output.stdout(), "out\n");
    assert_eq!(output.stderr(), "error!\n");
    assert_eq!(output.stdout_bytes(), 4);
    assert_eq!(output.stderr_bytes(), 7);
}

#[test]
fn what_projecting_cost_is_totalled_across_both_readers() {
    let mut output = DirectOutput::new(CallbackProjection::ModelSafe);

    output.add_projection_stats(2, 1);
    output.add_projection_stats(3, 0);

    assert_eq!(output.escaped_controls(), 5);
    assert_eq!(output.escaped_invalid(), 1);
}

#[test]
fn a_line_split_across_reads_is_one_line_to_a_watcher() {
    let mut output = DirectOutput::new(CallbackProjection::ModelSafe);
    let mut seen = Vec::new();
    for piece in ["he", "ll", "o wor", "ld\nrest"] {
        seen.extend(output.append(Stream::Stdout, piece.as_bytes(), piece).watched);
    }

    assert_eq!(watched(&seen), vec![(Stream::Stdout, "hello world\n".into())]);
    assert_eq!(watched(&output.finish()), vec![(Stream::Stdout, "rest".into())]);
}
