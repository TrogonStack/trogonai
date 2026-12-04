use super::*;

#[test]
fn the_ring_keeps_the_newest_events_in_order() {
    let mut trace = RenderTrace::new();
    for index in 0..(RENDER_METRICS_RING_CAPACITY as i64 + 3) {
        trace.record(Kind::Commit, index, "");
    }
    assert_eq!(trace.len(), RENDER_METRICS_RING_CAPACITY);
    assert_eq!(trace.events()[0].sequence(), 4);
    assert_eq!(trace.events()[0].timestamp_ms(), 3);
    assert_eq!(
        trace.events()[RENDER_METRICS_RING_CAPACITY - 1].sequence(),
        RENDER_METRICS_RING_CAPACITY as u64 + 3
    );

    let mut tail = placeholder_events(2);
    assert_eq!(trace.snapshot(&mut tail), 2);
    assert_eq!(tail[0].sequence(), RENDER_METRICS_RING_CAPACITY as u64 + 2);
    assert_eq!(trace.snapshot(&mut []), 0);
}

#[test]
fn details_are_bounded_and_reset_clears_the_ring() {
    let mut trace = RenderTrace::new();
    trace.record(Kind::SourceRewrite, 1, "view=20 history=17");
    let oversized = "x".repeat(MAX_DETAIL_BYTES + 10);
    trace.record(Kind::Transition, 2, &oversized);

    let mut events = placeholder_events(2);
    assert_eq!(trace.snapshot(&mut events), 2);
    assert_eq!(events[0].detail(), "view=20 history=17");
    assert!(!events[0].truncated());
    assert!(events[1].truncated());
    assert!(events[1].detail().len() <= MAX_DETAIL_BYTES);

    trace.clear();
    assert_eq!(trace.snapshot(&mut events), 0);
    trace.record(Kind::Reset, 3, "terminal_reset");
    assert_eq!(trace.snapshot(&mut events), 1);
    assert_eq!(events[0].sequence(), 1);
}

fn placeholder_events(count: usize) -> Vec<Event> {
    vec![
        Event {
            sequence: 0,
            timestamp_ms: 0,
            kind: Kind::Commit,
            detail: String::new(),
            truncated: false,
        };
        count
    ]
}
