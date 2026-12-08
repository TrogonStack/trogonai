use super::*;

#[test]
fn legacy_graph_projection_respects_its_cursor_and_restores_both_endpoints() {
    let old = br#"{"cursor":2,"state":{"related":[{"issue":"board/a","other":"board/b"}]}}"#;
    assert!(cached_graph(old, 1).is_none());
    let (cursor, graph) = cached_graph(old, 2).unwrap();
    assert_eq!(cursor, 2);
    assert_eq!(
        graph.related,
        [state_v1::RelatedEntry {
            issue: "board/a".into(),
            other: "board/b".into()
        }]
    );
}
