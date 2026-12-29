use super::*;

fn delivery_page(child: &str) -> wit::CandidatePage {
    wit::CandidatePage {
        generation: 1,
        start_offset: 2,
        next_offset: 1,
        high_watermark: 3,
        candidates: vec![wit::Candidate {
            child_id: child.into(),
            slot: 0,
        }],
        slots_read: 2,
        has_more: true,
    }
}

#[test]
fn child_delivery_allows_wraparound_but_refuses_self_edges_and_excess_scans() {
    let relationships = WasmRelationships {
        parent: SessionId::new("root").unwrap(),
        target: SessionId::new("owner").unwrap(),
    };
    let page = relationships
        .decode_page(delivery_page("child"), PageLimit::ONE, ScanLimit::MAX)
        .unwrap();
    assert_eq!(page.candidates[0].child_id.as_str(), "child");
    assert!(matches!(
        relationships.decode_page(delivery_page("owner"), PageLimit::ONE, ScanLimit::MAX),
        Err(IndexError::InvalidIndex)
    ));
    assert!(matches!(
        relationships.decode_page(delivery_page("child"), PageLimit::ONE, ScanLimit::new(1).unwrap()),
        Err(IndexError::InvalidIndex)
    ));
}
