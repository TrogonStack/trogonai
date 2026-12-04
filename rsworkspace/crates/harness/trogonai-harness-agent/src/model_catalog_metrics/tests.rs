use super::*;

#[test]
fn catalog_events_are_bounded_deduplicated_and_resettable() {
    let mut trace = ModelCatalogTrace::new();
    trace.record(Kind::Lookup, false, 1, "outcome=missing_entry model=p/m");
    trace.record(Kind::Lookup, false, 2, "outcome=missing_entry model=p/m");
    assert_eq!(trace.events().len(), 1);

    for index in 0..=MODEL_CATALOG_METRICS_RING_CAPACITY {
        trace.record(Kind::Load, true, index as i64, &format!("failure={index}"));
    }
    assert_eq!(trace.events().len(), MODEL_CATALOG_METRICS_RING_CAPACITY);
    assert_eq!(trace.events()[0].sequence(), 3);

    trace.record(
        Kind::ImageGate,
        true,
        50,
        &"é".repeat(MODEL_CATALOG_METRICS_MAX_DETAIL_BYTES),
    );
    assert!(trace.events().last().unwrap().truncated());
    assert!(
        trace
            .events()
            .last()
            .unwrap()
            .detail()
            .is_char_boundary(trace.events().last().unwrap().detail().len())
    );

    trace.clear();
    assert!(trace.is_empty());
}
