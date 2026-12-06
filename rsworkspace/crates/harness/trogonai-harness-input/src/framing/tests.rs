use std::sync::Arc;

use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter};

use super::*;

fn traced() -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some("input")))
        .with_sink(sink.clone());
    (tracer, sink)
}

fn framing(destination: Destination, max_buffer_len: usize) -> BracketedPaste {
    let mut paste = BracketedPaste::new();
    paste.begin(&Tracer::disabled(), destination, max_buffer_len);
    paste
}

fn finished(dropped: usize) -> Settlement {
    Settlement::Finish(Finish {
        dropped_suffix: DroppedSuffixBytes::new(dropped),
    })
}

fn feed(paste: &mut BracketedPaste, bytes: &[u8]) {
    for &byte in bytes {
        paste.consume_byte(byte);
    }
}

#[test]
fn a_prompt_paste_counts_its_content_and_not_its_end_marker() {
    let mut paste = framing(Destination::Nowhere, usize::MAX);
    feed(&mut paste, b"abc");
    feed(&mut paste, PASTE_END_MARKER);

    assert_eq!(paste.byte_count(), 3);
    assert_eq!(paste.destination(), Some(Destination::Nowhere));
    assert_eq!(paste.boundary(), Boundary::EndCandidate);
    assert_eq!(paste.settle_delivery_epoch(), finished(0));
}

#[test]
fn a_marker_that_is_only_nearly_the_end_marker_is_content() {
    let mut paste = framing(Destination::Nowhere, usize::MAX);
    let payload = b"\x1b[20\x1b[201;1~x";
    feed(&mut paste, payload);
    feed(&mut paste, PASTE_END_MARKER);

    assert_eq!(paste.byte_count(), payload.len());
    assert_eq!(paste.settle_delivery_epoch(), finished(0));
}

#[test]
fn the_composer_keeps_what_fits_and_counts_what_did_not() {
    let mut paste = framing(Destination::Field(Owner::Composer), 3);
    feed(&mut paste, b"abcd\x01");
    feed(&mut paste, PASTE_END_MARKER);

    assert_eq!(paste.captured(), b"abc");
    assert_eq!(paste.overflow_bytes(), 1);
    assert_eq!(paste.attempted_bytes(), 4);
}

#[test]
fn a_marker_that_did_not_fit_is_not_counted_as_overflow() {
    let mut exact = framing(Destination::Field(Owner::Composer), 1);
    exact.consume_byte(b'x');
    feed(&mut exact, PASTE_END_MARKER);
    assert_eq!(exact.overflow_bytes(), 0);

    let mut mismatch = framing(Destination::Field(Owner::Composer), 1);
    mismatch.consume_byte(b'x');
    feed(&mut mismatch, b"\x1b[20x");
    assert!(mismatch.overflow_bytes() > 0);
}

#[test]
fn an_overflow_survives_an_ignored_suffix() {
    let mut paste = framing(Destination::Field(Owner::Composer), 1);
    feed(&mut paste, b"xy");
    feed(&mut paste, PASTE_END_MARKER);
    paste.consume_byte(b'z');

    assert_eq!(paste.boundary(), Boundary::EndCandidate);
    assert!(paste.overflow_bytes() > 0);
    assert_eq!(paste.settle_delivery_epoch(), finished(1));
}

#[test]
fn dropping_the_rest_of_a_paste_keeps_the_marker_search_going() {
    let mut paste = framing(Destination::Field(Owner::Composer), usize::MAX);
    paste.consume_byte(b'x');
    paste.consume_byte(ESCAPE);
    paste.continue_discarding();
    feed(&mut paste, &PASTE_END_MARKER[1..]);

    assert_eq!(paste.settle_delivery_epoch(), finished(0));
    assert_eq!(paste.captured(), b"x");
    assert_eq!(paste.byte_count(), 0);
}

#[test]
fn handing_a_paste_over_ends_the_framing_and_keeps_the_bytes() {
    let mut paste = framing(Destination::Field(Owner::Composer), 1);
    feed(&mut paste, b"xy");
    feed(&mut paste, &PASTE_END_MARKER[..2]);

    paste.begin_handling();

    assert!(!paste.is_active());
    assert_eq!(paste.captured(), b"x");
    assert_eq!(paste.overflow_bytes(), 2);
}

#[test]
fn a_question_field_turns_a_pasted_tab_into_a_space() {
    let mut paste = framing(Destination::Field(Owner::QuestionFreeform), usize::MAX);
    feed(&mut paste, b"one\r\ttwo\x03");
    feed(&mut paste, PASTE_END_MARKER);

    assert_eq!(paste.captured(), b"one\r two");
}

#[test]
fn an_amendment_keeps_its_tabs_and_loses_every_embedded_escape() {
    let mut paste = framing(Destination::Field(Owner::ApprovalAmendment), usize::MAX);
    feed(
        &mut paste,
        b"pasted amendment marker \\x1b[200~\x1b[200~\x1b[201;1~\t\r",
    );
    feed(&mut paste, PASTE_END_MARKER);

    assert_eq!(paste.captured(), b"pasted amendment marker \\x1b[200~[200~[201;1~\t\r");
}

#[test]
fn a_read_that_ends_before_the_marker_leaves_the_paste_arriving() {
    let mut paste = framing(Destination::Field(Owner::Composer), usize::MAX);
    paste.consume_byte(b'x');

    assert!(paste.is_active());
    assert_eq!(paste.boundary(), Boundary::Capturing);
    assert_eq!(paste.settle_delivery_epoch(), Settlement::Unsettled);
}

#[test]
fn a_completed_marker_stays_the_pastes_until_the_read_ends() {
    let mut paste = framing(Destination::Field(Owner::Composer), usize::MAX);
    feed(&mut paste, b"safe");
    feed(&mut paste, PASTE_END_MARKER);

    assert!(paste.is_active());
    assert_eq!(paste.captured(), b"safe");
    assert_eq!(paste.boundary(), Boundary::EndCandidate);
    assert_eq!(paste.settle_delivery_epoch(), finished(0));
}

#[test]
fn a_suffix_in_the_same_read_is_counted_and_never_captured() {
    let mut paste = framing(Destination::Field(Owner::Composer), usize::MAX);
    feed(&mut paste, b"safe");
    feed(&mut paste, PASTE_END_MARKER);
    paste.consume_byte(b'\r');
    feed(&mut paste, PASTE_END_MARKER);

    assert!(paste.is_active());
    assert_eq!(paste.captured(), b"safe");
    assert_eq!(paste.boundary(), Boundary::EndCandidate);
    assert_eq!(paste.unsafe_suffix_bytes(), 1 + PASTE_END_MARKER.len());
    assert_eq!(paste.settle_delivery_epoch(), finished(1 + PASTE_END_MARKER.len()));
}

#[test]
fn every_dropped_capture_says_what_it_dropped_and_why() {
    let (tracer, sink) = traced();

    let mut decision = framing(Destination::Nowhere, usize::MAX);
    decision.reset_with_trace(&tracer, ResetReason::SessionReset);

    let mut composer = framing(Destination::Field(Owner::Composer), usize::MAX);
    feed(&mut composer, b"buffered");
    composer.reset_with_trace(&tracer, ResetReason::Shutdown);

    let mut stale = framing(Destination::Nowhere, usize::MAX);
    feed(&mut stale, b"old");
    stale.begin_handling();
    stale.captured_mut().extend_from_slice(b"old");
    stale.reset_with_trace(&tracer, ResetReason::NewPasteStaleState);

    let mut failed = BracketedPaste::new();
    failed.captured_mut().extend_from_slice(b"pending");
    failed.reset_with_trace(
        &tracer,
        ResetReason::FinalizeFailed(FinalizeFailure::new(Owner::Composer, "OutOfMemory")),
    );

    let written = sink.written();
    for expected in [
        "decision prompt paste dropped bytes=0 reason=session_reset",
        "composer paste dropped bytes=8 reason=shutdown",
        "decision prompt paste dropped bytes=3 reason=new_paste_stale_state",
        "composer paste dropped bytes=3 reason=new_paste_stale_state",
        "composer paste dropped bytes=7 reason=finalize_failed error=OutOfMemory",
    ] {
        assert!(written.contains(expected), "missing {expected} in {written}");
    }
}

#[test]
fn a_capture_abandoned_at_shutdown_is_reported_once() {
    let (tracer, sink) = traced();

    framing(Destination::Nowhere, usize::MAX).shut_down(&tracer);

    let mut composer = framing(Destination::Field(Owner::Composer), usize::MAX);
    feed(&mut composer, b"pending");
    composer.shut_down(&tracer);

    let written = sink.written();
    assert_eq!(
        written
            .matches("decision prompt paste dropped bytes=0 reason=shutdown")
            .count(),
        1
    );
    assert_eq!(
        written
            .matches("composer paste dropped bytes=7 reason=shutdown")
            .count(),
        1
    );
}

#[test]
fn a_capture_with_no_destination_left_is_still_the_composers() {
    let (tracer, sink) = traced();
    let mut paste = BracketedPaste::new();
    paste.captured_mut().extend_from_slice(b"orphan");
    paste.reset_with_trace(&tracer, ResetReason::InvalidUtf8);

    assert!(
        sink.written()
            .contains("composer paste dropped bytes=6 reason=invalid_utf8")
    );
}

#[test]
fn nothing_is_said_about_a_reset_that_dropped_nothing() {
    let (tracer, sink) = traced();
    let mut paste = BracketedPaste::new();
    paste.reset_with_trace(&tracer, ResetReason::InvalidUtf8);
    paste.reset_with_trace(&tracer, ResetReason::SessionReset);
    paste.reset_with_trace(
        &tracer,
        ResetReason::FinalizeFailed(FinalizeFailure::new(Owner::Composer, "OutOfMemory")),
    );

    assert!(sink.lines().is_empty());
}

#[test]
fn a_refused_paste_reports_what_the_composer_tried_to_paste() {
    let (tracer, sink) = traced();
    let mut paste = framing(Destination::Field(Owner::Composer), 2);
    feed(&mut paste, b"abcde");
    paste.reset_with_trace(&tracer, ResetReason::InputLimit(Owner::Composer));

    assert!(
        sink.written()
            .contains("composer paste dropped bytes=5 reason=input_limit")
    );
}

#[test]
fn a_refused_prompt_paste_reports_only_what_it_held() {
    let (tracer, sink) = traced();
    let mut paste = framing(Destination::Field(Owner::QuestionFreeform), 2);
    feed(&mut paste, b"abcde");
    paste.reset_with_trace(&tracer, ResetReason::InputLimit(Owner::QuestionFreeform));

    assert!(
        sink.written()
            .contains("question freeform paste dropped bytes=2 reason=input_limit")
    );
}

#[test]
fn beginning_a_second_paste_reports_the_one_it_replaced() {
    let (tracer, sink) = traced();
    let mut paste = framing(Destination::Field(Owner::Composer), usize::MAX);
    feed(&mut paste, b"first");
    paste.begin(&tracer, Destination::Field(Owner::Composer), usize::MAX);

    assert!(
        sink.written()
            .contains("composer paste dropped bytes=5 reason=new_paste_stale_state")
    );
    assert!(paste.captured().is_empty());
    assert!(paste.is_active());
}

#[test]
fn only_the_composer_may_paste_a_whole_file() {
    let limits = InputLimits::DEFAULT;
    assert_eq!(
        limits.for_destination(Destination::Field(Owner::Composer)),
        8 * 1024 * 1024
    );
    assert_eq!(
        limits.for_destination(Destination::Field(Owner::QuestionFreeform)),
        4096
    );
    assert_eq!(
        limits.for_destination(Destination::Field(Owner::ApprovalAmendment)),
        4096
    );
    assert_eq!(limits.for_destination(Destination::Nowhere), 4096);

    let single = InputLimits::single(7);
    assert_eq!(single.composer_bytes(), 7);
    assert_eq!(single.decision_bytes(), 7);
    assert_eq!(single.for_destination(Destination::Field(Owner::Composer)), 7);
}

#[test]
fn a_delivered_paste_leaves_nothing_behind() {
    let mut paste = framing(Destination::Field(Owner::Composer), 4);
    feed(&mut paste, b"abcdef");
    paste.finish_handled();

    assert!(!paste.is_active());
    assert!(paste.captured().is_empty());
    assert_eq!(paste.overflow_bytes(), 0);
    assert_eq!(paste.attempted_bytes(), 0);
    assert_eq!(paste.byte_count(), 0);
}

fn assert_zeroed_capacity(buffer: &mut Vec<u8>) {
    let capacity = buffer.capacity();
    assert!(capacity > 0);
    buffer.resize(capacity, 0);
    assert!(buffer.iter().all(|&byte| byte == 0));
    buffer.clear();
}

#[test]
fn an_authorization_code_paste_zeroes_retained_capacity_after_handling_and_reset() {
    let (tracer, _sink) = traced();
    let mut paste = BracketedPaste::new();
    paste.begin(&tracer, Destination::AuthCode, 64);
    feed(&mut paste, b"temporary-code");
    assert!(paste.captured_mut().capacity() > 0);
    assert_eq!(paste.captured()[0], b't');

    paste.begin_handling();
    paste.finish_secret_handled();
    assert_zeroed_capacity(paste.captured_mut());

    paste.begin(&tracer, Destination::AuthCode, 64);
    feed(&mut paste, b"second-code");
    paste.reset_secret_with_trace(&tracer, ResetReason::SessionReset);
    assert_zeroed_capacity(paste.captured_mut());
}
