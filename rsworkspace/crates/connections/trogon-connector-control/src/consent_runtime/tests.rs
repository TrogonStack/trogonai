use super::subject_patterns_overlap;

#[test]
fn subject_overlap_respects_nats_wildcards() {
    assert!(subject_patterns_overlap("a.b.>", "a.b.>"));
    assert!(subject_patterns_overlap("a.b.>", "a.b.c"));
    assert!(subject_patterns_overlap("a.*.>", "a.b.c"));
    assert!(subject_patterns_overlap("a.>", "a.*"));
    assert!(!subject_patterns_overlap("a.b.>", "a.c.>"));
    assert!(!subject_patterns_overlap("a.b", "a.b.c"));
    assert!(!subject_patterns_overlap("a.>", "a"));
    assert!(!subject_patterns_overlap("a.*.c", "a.b.d"));
}
