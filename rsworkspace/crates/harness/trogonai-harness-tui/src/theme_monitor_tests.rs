use std::sync::Arc;

use trogonai_harness_host::trace::CapturingTraceSink;

use super::*;

const RESPONSE_FENCE: &[u8] = b"\x1b[?1;2c";

const OSC11_WHITE: &[u8] = b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\";
const OSC11_NEAR_BLACK: &[u8] = b"\x1b]11;rgb:1c1c/1c1c/1c1c\x1b\\";
const OSC11_BLACK_BELL_TERMINATED: &[u8] = b"\x1b]11;rgb:0000/0000/0000\x07";
const OSC11_WHITE_BELL_TERMINATED: &[u8] = b"\x1b]11;rgb:ffff/ffff/ffff\x07";

fn silent() -> Tracer {
    Tracer::disabled()
}

fn recording() -> (Tracer, Arc<CapturingTraceSink>) {
    let sink = Arc::new(CapturingTraceSink::new());
    (Tracer::disabled().with_sink(sink.clone()), sink)
}

fn ms(milliseconds: u64) -> Duration {
    Duration::from_millis(milliseconds)
}

fn started() -> Monitor {
    let mut monitor = Monitor::default();
    monitor.start();
    monitor
}

fn feed_all(monitor: &mut Monitor, bytes: &[u8], now: Duration) {
    for &byte in bytes {
        monitor.feed(byte, now, &silent());
    }
}

fn begin_background_sample(monitor: &mut Monitor, now: Duration) {
    assert_eq!(monitor.take_query_request(now), Some(QueryRequest::ResponseFence));
    feed_all(monitor, RESPONSE_FENCE, now + ms(1));
    assert_eq!(monitor.take_query_request(now + ms(2)), Some(QueryRequest::Background));
}

fn settled_after_a_background(background: &[u8]) -> Option<ThemeUpdate> {
    let mut monitor = started();
    feed_all(&mut monitor, LIGHT_RESPONSE, Duration::ZERO);
    begin_background_sample(&mut monitor, Duration::ZERO);

    feed_all(&mut monitor, background, ms(3));
    feed_all(&mut monitor, RESPONSE_FENCE, ms(4));
    monitor.take_settled_update()
}

#[test]
fn a_theme_notification_is_a_reason_to_ask_for_a_fenced_background_sample() {
    let mut monitor = started();
    feed_all(&mut monitor, DARK_RESPONSE, Duration::ZERO);

    assert_eq!(
        monitor.take_query_request(Duration::ZERO),
        Some(QueryRequest::ResponseFence)
    );
    assert_eq!(monitor.take_query_request(Duration::ZERO), None);
    feed_all(&mut monitor, RESPONSE_FENCE, ms(1));
    assert_eq!(monitor.take_query_request(ms(2)), Some(QueryRequest::Background));
    assert_eq!(monitor.take_query_request(ms(2)), None);
}

#[test]
fn a_background_between_two_fences_settles_the_theme_it_names() {
    let update = settled_after_a_background(OSC11_WHITE).expect("a fenced sample settles");

    assert!(update.is_light());
    assert_eq!(update.rgb().map(Rgb::red), Some(0xff));
}

#[test]
fn the_terminal_is_believed_about_its_own_background_however_dark_it_is() {
    let update = settled_after_a_background(OSC11_NEAR_BLACK).expect("a fenced sample settles");

    assert!(!update.is_light());
    assert_eq!(update.rgb().map(Rgb::red), Some(0x1c));
}

#[test]
fn the_last_background_before_the_fence_is_the_one_that_counts() {
    let mut monitor = started();
    feed_all(&mut monitor, LIGHT_RESPONSE, Duration::ZERO);
    begin_background_sample(&mut monitor, Duration::ZERO);

    feed_all(&mut monitor, OSC11_NEAR_BLACK, ms(3));
    feed_all(&mut monitor, OSC11_WHITE, ms(4));
    feed_all(&mut monitor, RESPONSE_FENCE, ms(5));

    let update = monitor.take_settled_update().expect("a fenced sample settles");
    assert!(update.is_light());
    assert_eq!(update.rgb().map(Rgb::red), Some(0xff));
}

#[test]
fn a_background_that_arrived_before_it_was_asked_for_is_not_a_sample() {
    let mut monitor = started();
    feed_all(&mut monitor, LIGHT_RESPONSE, Duration::ZERO);
    assert_eq!(
        monitor.take_query_request(Duration::ZERO),
        Some(QueryRequest::ResponseFence)
    );

    feed_all(&mut monitor, OSC11_NEAR_BLACK, ms(1));
    feed_all(&mut monitor, RESPONSE_FENCE, ms(2));
    assert_eq!(monitor.take_settled_update(), None);

    assert_eq!(monitor.take_query_request(ms(3)), Some(QueryRequest::Background));
    feed_all(&mut monitor, RESPONSE_FENCE, ms(4));
    assert_eq!(monitor.take_settled_update(), None);

    feed_all(&mut monitor, OSC11_WHITE, ms(4));
    feed_all(&mut monitor, RESPONSE_FENCE, ms(5));

    let update = monitor.take_settled_update().expect("a fenced sample settles");
    assert!(update.is_light());
    assert_eq!(update.rgb().map(Rgb::red), Some(0xff));
}

#[test]
fn a_query_the_terminal_never_answered_settles_on_what_the_notification_said() {
    let mut monitor = started();
    feed_all(&mut monitor, LIGHT_RESPONSE, Duration::ZERO);
    begin_background_sample(&mut monitor, Duration::ZERO);

    let timed_out = BACKGROUND_RESPONSE_TIMEOUT + ms(2);
    monitor.poll(timed_out, &silent());
    let fallback = monitor
        .take_settled_update()
        .expect("the notification settles on its own");
    assert!(fallback.is_light());
    assert_eq!(fallback.rgb(), None);

    for &byte in OSC11_WHITE {
        let result = monitor.feed(byte, BACKGROUND_RESPONSE_TIMEOUT + ms(1), &silent());
        assert!(
            matches!(result, FeedResult::Pending | FeedResult::Consumed),
            "a reply to a query trogonai gave up on is still the terminal's"
        );
    }
    assert_eq!(monitor.take_settled_update(), None);
    assert_eq!(monitor.take_query_request(timed_out), None);
    assert_eq!(monitor.take_query_request(timed_out + ms(10_000)), None);
}

#[test]
fn a_query_that_could_not_be_written_settles_on_what_the_notification_said() {
    let mut monitor = started();
    feed_all(&mut monitor, LIGHT_RESPONSE, Duration::ZERO);
    assert_eq!(
        monitor.take_query_request(Duration::ZERO),
        Some(QueryRequest::ResponseFence)
    );

    monitor.fail_query();
    let fallback = monitor
        .take_settled_update()
        .expect("the notification settles on its own");
    assert!(fallback.is_light());
    assert_eq!(fallback.rgb(), None);
    assert_eq!(monitor.take_query_request(ms(10_000)), None);
}

#[test]
fn a_background_arriving_long_after_the_query_is_still_never_shown_to_the_person() {
    let mut monitor = started();
    feed_all(&mut monitor, DARK_RESPONSE, Duration::ZERO);
    begin_background_sample(&mut monitor, Duration::ZERO);

    monitor.poll(BACKGROUND_RESPONSE_TIMEOUT + ms(2), &silent());
    assert_eq!(monitor.take_settled_update().map(ThemeUpdate::is_light), Some(false));

    let late = BACKGROUND_RESPONSE_TIMEOUT * 5;
    for &byte in OSC11_BLACK_BELL_TERMINATED {
        let result = monitor.feed(byte, late, &silent());
        assert!(
            matches!(result, FeedResult::Pending | FeedResult::Consumed),
            "an OSC 11 reply is terminal traffic however late it is"
        );
    }
    assert_eq!(monitor.take_settled_update(), None);
}

#[test]
fn a_partial_candidate_that_times_out_reaches_the_person_exactly_once() {
    let mut monitor = started();
    feed_all(&mut monitor, b"\x1b[", Duration::ZERO);
    assert!(monitor.has_pending_input());

    monitor.poll(RESPONSE_IDLE_TIMEOUT, &silent());
    let mut replayed = Vec::new();
    while let Some(byte) = monitor.take_deferred_byte() {
        assert!(monitor.has_pending_input());
        assert!(monitor.consume_deferred_input_dispatch());
        replayed.push(byte);
    }

    assert_eq!(replayed, b"\x1b[");
    assert!(!monitor.has_pending_input());
}

#[test]
fn an_escape_the_person_pressed_is_told_apart_from_the_reply_right_behind_it() {
    let mut monitor = started();
    feed_all(&mut monitor, DARK_RESPONSE, Duration::ZERO);
    assert_eq!(
        monitor.take_query_request(Duration::ZERO),
        Some(QueryRequest::ResponseFence)
    );

    assert_eq!(monitor.feed(0x1b, ms(1), &silent()), FeedResult::Pending);
    let FeedResult::Forward(forwarded) = monitor.feed(RESPONSE_FENCE[0], ms(1), &silent()) else {
        panic!("a second escape hands the first one on");
    };
    assert_eq!(forwarded.bytes(), b"\x1b");
    feed_all(&mut monitor, &RESPONSE_FENCE[1..], ms(1));

    assert_eq!(monitor.take_query_request(ms(2)), Some(QueryRequest::Background));
}

#[test]
fn a_device_attributes_reply_that_is_malformed_reaches_the_person() {
    let mut monitor = started();

    let mut forwarded = Vec::new();
    for &byte in b"\x1b[?;c" {
        match monitor.feed(byte, Duration::ZERO, &silent()) {
            FeedResult::Forward(bytes) => forwarded.extend_from_slice(bytes.bytes()),
            FeedResult::Pending => {}
            FeedResult::Consumed => panic!("nothing here is a reply trogonai asked for"),
        }
    }

    assert_eq!(forwarded, b"\x1b[?;c");
}

#[test]
fn a_half_arrived_background_is_dropped_without_its_bytes_reaching_the_trace() {
    let (tracer, sink) = recording();
    let mut monitor = started();
    let incomplete = b"\x1b]11;rgb:ffff";
    for &byte in incomplete {
        monitor.feed(byte, Duration::ZERO, &tracer);
    }

    monitor.poll(RESPONSE_IDLE_TIMEOUT, &tracer);
    assert_eq!(monitor.take_deferred_byte(), None);
    assert!(!monitor.has_pending_input());

    let trace = sink.written();
    assert_eq!(
        trace
            .matches(&format!(
                "theme osc11 candidate dropped bytes={} reason=osc11_idle_timeout",
                incomplete.len()
            ))
            .count(),
        1
    );
    assert!(
        !trace.contains("ffff"),
        "what the terminal said its background is stays out of the log"
    );
}

#[test]
fn a_half_arrived_escape_sequence_is_handed_on_rather_than_dropped_as_a_background() {
    let (tracer, sink) = recording();
    let mut monitor = started();
    for &byte in b"\x1b[" {
        monitor.feed(byte, Duration::ZERO, &tracer);
    }
    monitor.poll(RESPONSE_IDLE_TIMEOUT, &tracer);

    assert!(monitor.take_deferred_byte().is_some());
    monitor.consume_deferred_input_dispatch();
    assert!(monitor.take_deferred_byte().is_some());
    monitor.consume_deferred_input_dispatch();

    assert!(!sink.written().contains("osc11_idle_timeout"));
}

#[test]
fn a_notification_during_a_sample_throws_the_sample_away_and_asks_again() {
    let (tracer, sink) = recording();
    let mut monitor = started();
    feed_all(&mut monitor, DARK_RESPONSE, Duration::ZERO);
    begin_background_sample(&mut monitor, Duration::ZERO);

    for &byte in LIGHT_RESPONSE {
        monitor.feed(byte, ms(3), &tracer);
    }
    assert_eq!(monitor.take_query_request(ms(3)), None);

    for &byte in OSC11_BLACK_BELL_TERMINATED {
        monitor.feed(byte, ms(4), &tracer);
    }
    for &byte in RESPONSE_FENCE {
        monitor.feed(byte, ms(5), &tracer);
    }
    assert_eq!(monitor.take_settled_update(), None);
    assert!(
        sink.written()
            .contains("theme_sample_dropped reason=newer_notification")
    );

    begin_background_sample(&mut monitor, ms(6));
    feed_all(&mut monitor, OSC11_WHITE_BELL_TERMINATED, ms(9));
    feed_all(&mut monitor, RESPONSE_FENCE, ms(10));
    assert_eq!(monitor.take_settled_update().map(ThemeUpdate::is_light), Some(true));
}

#[test]
fn a_candidate_that_fills_the_monitor_is_handed_on_with_the_byte_that_overflowed_it() {
    let mut monitor = started();
    feed_all(&mut monitor, DARK_RESPONSE, Duration::ZERO);
    assert_eq!(
        monitor.take_query_request(Duration::ZERO),
        Some(QueryRequest::ResponseFence)
    );

    let mut candidate = [b'x'; MAX_CANDIDATE_BYTES];
    candidate[..OSC11_PREFIX.len()].copy_from_slice(OSC11_PREFIX);
    for &byte in &candidate {
        assert_eq!(
            monitor.feed(byte, ms(1), &silent()),
            FeedResult::Pending,
            "a reply that could still be an OSC 11 is held"
        );
    }

    let FeedResult::Forward(forwarded) = monitor.feed(b'y', ms(1), &silent()) else {
        panic!("a candidate that cannot grow is handed on");
    };
    assert_eq!(forwarded.bytes().len(), MAX_CANDIDATE_BYTES + 1);
    assert_eq!(forwarded.bytes()[MAX_CANDIDATE_BYTES], b'y');
}

#[test]
fn nothing_is_owned_or_queried_before_the_monitor_starts() {
    let mut monitor = Monitor::default();

    assert!(!monitor.owns_input());
    let FeedResult::Forward(forwarded) = monitor.feed(0x1b, Duration::ZERO, &silent()) else {
        panic!("a monitor that has not started owns nothing");
    };
    assert_eq!(forwarded.bytes(), b"\x1b");

    monitor.start();
    assert!(!monitor.owns_input());
    assert_eq!(monitor.take_query_request(Duration::ZERO), None);
    assert_eq!(monitor.take_query_request(ms(10_000)), None);
    assert!(!monitor.owns_input());

    feed_all(&mut monitor, LIGHT_RESPONSE, ms(10_000));
    assert_eq!(
        monitor.take_query_request(ms(10_000)),
        Some(QueryRequest::ResponseFence)
    );
    assert!(monitor.owns_input());
}
