use super::*;

#[test]
fn the_ring_keeps_the_newest_events_in_order() {
    let mut trace = CompactionTrace::new();
    for index in 0..(RING_CAPACITY as i64 + 3) {
        trace.record("decision", 0, 0, 0, false, index, "");
    }
    assert_eq!(trace.len(), RING_CAPACITY);
    assert_eq!(trace.events()[0].sequence(), 4);
    assert_eq!(trace.events()[0].timestamp_ms(), 3);

    let mut tail = placeholder_events(2);
    assert_eq!(trace.snapshot(&mut tail), 2);
    assert_eq!(tail[0].sequence(), RING_CAPACITY as u64 + 2);
    assert_eq!(trace.snapshot(&mut []), 0);
}

#[test]
fn details_are_bounded_and_reset_clears_the_ring() {
    let mut trace = CompactionTrace::new();
    trace.record(
        "decision",
        7,
        3,
        0,
        false,
        1,
        "automatic_threshold tokens=279466/280000",
    );
    let oversized = "x".repeat(MAX_DETAIL_BYTES + 10);
    trace.record("retention_exhausted", 7, 4, 0, true, 2, &oversized);

    let mut events = placeholder_events(2);
    assert_eq!(trace.snapshot(&mut events), 2);
    assert_eq!(events[0].name(), "decision");
    assert_eq!(events[0].detail(), "automatic_threshold tokens=279466/280000");
    assert!(!events[0].failed());
    assert_eq!(events[0].turn_id(), 7);
    assert_eq!(events[0].step_id(), 3);
    assert_eq!(events[1].name(), "retention_exhausted");
    assert!(events[1].failed());
    assert!(events[1].truncated());
    assert!(events[1].detail().len() <= MAX_DETAIL_BYTES);

    trace.clear();
    assert_eq!(trace.snapshot(&mut events), 0);
    trace.record("installed", 8, 0, 0, false, 3, "kept_users=3");
    assert_eq!(trace.snapshot(&mut events), 1);
    assert_eq!(events[0].sequence(), 1);
}

fn placeholder_events(count: usize) -> Vec<Event> {
    vec![
        Event {
            sequence: 0,
            timestamp_ms: 0,
            turn_id: 0,
            step_id: 0,
            subagent_id: 0,
            failed: false,
            name: String::new(),
            detail: String::new(),
            truncated: false,
        };
        count
    ]
}
