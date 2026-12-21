use super::*;

fn append_forwarded(result: FeedResult, forwarded: &mut Vec<u8>) -> Option<Position> {
    match result {
        FeedResult::Pending | FeedResult::LateResponse => None,
        FeedResult::Position(position) => Some(position),
        FeedResult::Forward(bytes) => {
            forwarded.extend_from_slice(bytes.bytes());
            None
        }
    }
}

fn at(row: u16, col: u16) -> Position {
    Position::new(row, col).expect("a test position counts from one")
}

fn ms(milliseconds: u64) -> Duration {
    Duration::from_millis(milliseconds)
}

fn feed_all(probe: &mut Parser, bytes: &[u8], forwarded: &mut Vec<u8>) -> Option<Position> {
    let mut found = None;
    for &byte in bytes {
        found = append_forwarded(probe.feed(byte), forwarded).or(found);
    }
    found
}

#[test]
fn everything_typed_before_a_reply_is_handed_on_however_much_of_it_there_is() {
    for backlog in [255, 256, 257, 5_000_000] {
        let mut probe = Parser::default();
        probe.begin(Protocol::Private, ms(100)).expect("idle");

        let mut forwarded = Vec::new();
        for _ in 0..backlog {
            assert_eq!(append_forwarded(probe.feed(b'x'), &mut forwarded), None);
        }
        assert_eq!(
            feed_all(&mut probe, b"\x1b[?12;1R\x1b[?12;2R", &mut forwarded),
            Some(at(12, 1))
        );

        assert_eq!(forwarded.len(), backlog, "{backlog} bytes of backlog");
        assert!(forwarded.iter().all(|&byte| byte == b'x'));
        assert!(probe.can_begin());
    }
}

#[test]
fn a_reply_arriving_in_pieces_is_still_one_reply() {
    let mut probe = Parser::default();
    probe.begin(Protocol::Private, ms(100)).expect("idle");

    let mut forwarded = Vec::new();
    assert_eq!(feed_all(&mut probe, b"\x1b[?7;", &mut forwarded), None);
    assert!(forwarded.is_empty());

    assert_eq!(feed_all(&mut probe, b"1R", &mut forwarded), None);
    assert!(probe.has_pending_input());

    assert_eq!(feed_all(&mut probe, b"\x1b[?7;2R", &mut forwarded), Some(at(7, 1)));
    assert!(forwarded.is_empty());
    assert!(!probe.has_pending_input());
}

#[test]
fn a_modified_f3_is_handed_on_and_only_the_private_report_is_taken() {
    let mut probe = Parser::default();
    probe.begin(Protocol::Private, ms(100)).expect("idle");

    let mut forwarded = Vec::new();
    assert_eq!(feed_all(&mut probe, b"\x1b[1;2R", &mut forwarded), None);
    assert_eq!(forwarded, b"\x1b[1;2R");

    assert_eq!(
        feed_all(&mut probe, b"\x1b[?5;1R\x1b[?5;2R", &mut forwarded),
        Some(at(5, 1))
    );
    assert_eq!(forwarded, b"\x1b[1;2R");
}

#[test]
fn a_probe_that_times_out_hands_back_what_it_held_and_discards_the_late_reply() {
    let mut probe = Parser::default();
    probe.begin(Protocol::Private, ms(100)).expect("idle");

    for &byte in b"\x1b[?12" {
        assert_eq!(probe.feed(byte), FeedResult::Pending);
    }
    assert!(probe.has_pending_input());

    assert_eq!(probe.poll(ms(100)), PollResult::ProbeTimedOut);

    let mut replayed = Vec::new();
    while let Some(byte) = probe.take_deferred_byte() {
        assert!(probe.has_pending_input());
        assert!(probe.consume_deferred_input_dispatch());
        assert!(!probe.consume_deferred_input_dispatch());
        replayed.push(byte);
    }
    assert_eq!(replayed, b"\x1b[?12");
    assert!(!probe.can_begin());
    assert!(!probe.has_pending_input());

    let mut saw_late_response = false;
    for &byte in b"\x1b[?8;1R\x1b[?8;2R" {
        match probe.feed(byte) {
            FeedResult::LateResponse => saw_late_response = true,
            FeedResult::Pending => {}
            other => panic!("a late reply is neither handed on nor measured: {other:?}"),
        }
    }
    assert!(saw_late_response);
    assert!(probe.can_begin());
}

#[test]
fn one_probe_can_follow_another() {
    let mut probe = Parser::default();
    let mut forwarded = Vec::new();

    probe.begin(Protocol::Private, ms(100)).expect("idle");
    assert_eq!(
        feed_all(&mut probe, b"\x1b[?2;1R\x1b[?2;2R", &mut forwarded),
        Some(at(2, 1))
    );

    probe.begin(Protocol::Private, ms(200)).expect("idle again");
    assert_eq!(
        feed_all(&mut probe, b"\x9b?4;1R\x9b?4;2R", &mut forwarded),
        Some(at(4, 1))
    );
    assert!(forwarded.is_empty());
}

#[test]
fn a_modified_f3_before_a_tagged_reply_is_handed_on() {
    let mut probe = Parser::default();
    probe.begin(Protocol::AnsiTagged, ms(100)).expect("idle");

    let mut forwarded = Vec::new();
    assert_eq!(feed_all(&mut probe, b"\x1b[1;2R", &mut forwarded), None);
    assert_eq!(forwarded, b"\x1b[1;2R");

    assert_eq!(
        feed_all(&mut probe, b"\x1b[12;1R\x1b[12;2R", &mut forwarded),
        Some(at(12, 1))
    );
    assert_eq!(forwarded, b"\x1b[1;2R");
}

#[test]
fn every_legacy_f3_modifier_is_handed_on_rather_than_taken_for_a_reply() {
    for modifier in 2..=64u8 {
        let mut probe = Parser::default();
        probe.begin(Protocol::AnsiTagged, ms(100)).expect("idle");

        let sequence = format!("\x1b[1;{modifier}R");
        let mut forwarded = Vec::new();
        assert_eq!(feed_all(&mut probe, sequence.as_bytes(), &mut forwarded), None);
        assert_eq!(forwarded, sequence.as_bytes(), "modifier {modifier}");
    }
}

#[test]
fn the_modified_f3_three_and_four_pair_is_handed_on() {
    let mut probe = Parser::default();
    probe.begin(Protocol::AnsiTagged, ms(100)).expect("idle");

    let mut forwarded = Vec::new();
    assert_eq!(feed_all(&mut probe, b"\x1b[1;3R\x1b[1;4R", &mut forwarded), None);
    assert_eq!(forwarded, b"\x1b[1;3R\x1b[1;4R");

    assert_eq!(
        feed_all(&mut probe, b"\x1b[12;1R\x1b[12;2R", &mut forwarded),
        Some(at(12, 1))
    );
}

#[test]
fn a_reply_shaped_keystroke_after_the_reply_is_still_handed_on() {
    let mut probe = Parser::default();
    probe.begin(Protocol::AnsiTagged, ms(100)).expect("idle");

    let mut forwarded = Vec::new();
    assert_eq!(
        feed_all(&mut probe, b"\x1b[12;1R\x1b[12;2R\x1b[1;2R", &mut forwarded),
        Some(at(12, 1))
    );
    assert_eq!(forwarded, b"\x1b[1;2R");
}

#[test]
fn untagged_cursor_reports_are_handed_on_in_the_order_they_arrived() {
    let mut probe = Parser::default();
    probe.begin(Protocol::AnsiTagged, ms(100)).expect("idle");

    let mut forwarded = Vec::new();
    assert_eq!(feed_all(&mut probe, b"\x1b[1;2Rx", &mut forwarded), None);
    assert_eq!(forwarded, b"\x1b[1;2Rx");

    assert_eq!(
        feed_all(&mut probe, b"\x1b[7;1R\x1b[7;2R", &mut forwarded),
        Some(at(7, 1))
    );
    assert_eq!(forwarded, b"\x1b[1;2Rx");
}

#[test]
fn a_reply_shaped_paste_is_handed_on_and_the_measurement_still_lands() {
    let mut probe = Parser::default();
    probe.begin(Protocol::AnsiTagged, ms(100)).expect("idle");

    assert!(probe.suspend_for_paste());
    assert!(probe.intercepts_input());
    assert_eq!(probe.poll(ms(1_000)), PollResult::Nothing);

    let mut forwarded = Vec::new();
    assert_eq!(feed_all(&mut probe, b"\x1b[1;1R", &mut forwarded), None);
    assert!(forwarded.is_empty());

    assert_eq!(
        feed_all(&mut probe, b"x\x1b[12;1R\x1b[12;2R", &mut forwarded),
        Some(at(12, 1))
    );
    assert_eq!(forwarded, b"\x1b[1;1Rx");
    assert!(probe.can_begin());
}

#[test]
fn a_paste_during_the_late_window_still_ends_with_the_reply_discarded() {
    let mut probe = Parser::default();
    probe.begin(Protocol::AnsiTagged, ms(100)).expect("idle");
    assert_eq!(probe.poll(ms(100)), PollResult::ProbeTimedOut);

    assert!(!probe.suspend_for_paste());
    assert!(probe.intercepts_input());
    assert_eq!(probe.poll(ms(1_000)), PollResult::Nothing);

    let mut saw_late_response = false;
    for &byte in b"\x1b[12;1R\x1b[12;2R" {
        match probe.feed(byte) {
            FeedResult::LateResponse => saw_late_response = true,
            FeedResult::Pending => {}
            other => panic!("a late reply is neither handed on nor measured: {other:?}"),
        }
    }
    assert!(saw_late_response);
    assert!(probe.can_begin());
}

#[test]
fn a_paste_the_measurement_outlives_resumes_it_rather_than_the_late_window() {
    let mut probe = Parser::default();
    probe.begin(Protocol::AnsiTagged, ms(100)).expect("idle");
    assert!(probe.suspend_for_paste());
    assert!(probe.resume_after_paste(ms(500)));
    assert_eq!(probe.poll(ms(599)), PollResult::Nothing);
    assert_eq!(probe.poll(ms(600)), PollResult::ProbeTimedOut);

    assert!(!probe.suspend_for_paste());
    assert!(!probe.resume_after_paste(ms(700)));
    assert!(!probe.resume_after_paste(ms(700)));
    assert_eq!(probe.poll(ms(800)), PollResult::LateWindowExpired);
    assert!(probe.can_begin());
}

#[test]
fn each_query_takes_its_two_reports_inside_one_synchronized_update() {
    assert_eq!(
        query_bytes(Protocol::AnsiTagged),
        "\x1b[?2026h\x1b7\x1b[1G\x1b[6n\x1b[2G\x1b[6n\x1b8\x1b[?2026l"
    );
    assert_eq!(
        query_bytes(Protocol::Private),
        "\x1b[?2026h\x1b7\x1b[1G\x1b[?6n\x1b[2G\x1b[?6n\x1b8\x1b[?2026l"
    );
}

#[test]
fn a_reply_surrounded_by_other_bytes_is_still_found() {
    assert_eq!(parse_position_response(b"noise\x1b[42;7Rtail"), Ok(at(42, 7)));
}

#[test]
fn a_report_with_a_coordinate_that_is_not_one_is_not_a_position() {
    for sample in [
        &b""[..],
        b"\x1b[0;1R",
        b"\x1b[1;0R",
        b"\x1b[;1R",
        b"\x1b[1;R",
        b"\x1b[1;1",
        b"\x1b[999999;1R",
        b"\x1b[1;999999R",
        b"\x9b1;1R",
    ] {
        assert_eq!(find_position_response(sample), None, "{sample:?}");
        assert_eq!(
            parse_position_response(sample),
            Err(ResponseParseError::CursorPositionUnavailable),
            "{sample:?}"
        );
    }
}

#[test]
fn the_timeout_measures_silence_rather_than_how_long_the_read_took() {
    let mut probe = Parser::default();
    probe.begin(Protocol::Private, ms(100)).expect("idle");

    probe.note_input_activity(ms(90));
    assert_eq!(probe.poll(ms(189)), PollResult::Nothing);
    assert_eq!(probe.poll(ms(190)), PollResult::ProbeTimedOut);
}

#[test]
fn a_second_probe_is_refused_while_one_is_outstanding() {
    let mut probe = Parser::default();
    probe.begin(Protocol::Private, ms(100)).expect("idle");
    assert_eq!(
        probe.begin(Protocol::Private, ms(200)),
        Err(BeginError::CursorProbeBusy)
    );

    probe.cancel();
    assert!(probe.can_begin());
    assert!(probe.begin(Protocol::AnsiTagged, ms(300)).is_ok());
}

#[test]
fn a_candidate_longer_than_the_probe_holds_is_handed_on_whole() {
    let mut probe = Parser::default();
    probe.begin(Protocol::Private, ms(100)).expect("idle");

    let overlong = (*b"\x1b[").into_iter().chain(core::iter::repeat_n(b'?', 70));
    let mut forwarded = Vec::new();
    for byte in overlong {
        append_forwarded(probe.feed(byte), &mut forwarded);
    }

    assert_eq!(forwarded.len(), 72);
    assert_eq!(
        feed_all(&mut probe, b"\x1b[?3;1R\x1b[?3;2R", &mut forwarded),
        Some(at(3, 1))
    );
}

#[test]
fn a_deadline_past_the_end_of_time_stays_there_rather_than_wrapping() {
    let mut probe = Parser::default();
    probe.begin(Protocol::Private, Duration::MAX).expect("idle");
    probe.note_input_activity(Duration::MAX);

    assert_eq!(probe.poll(Duration::MAX), PollResult::ProbeTimedOut);
}
