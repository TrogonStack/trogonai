use super::*;

#[test]
fn subjects_keep_each_id_in_one_token() {
    assert_eq!(
        probe_subject("brd-a.b", "task>*"),
        "trogonai.board.live_run.v1.probe.6272642d612e62.7461736b3e2a"
    );
    assert_ne!(probe_subject("ab", "c"), probe_subject("a", "bc"));
}
