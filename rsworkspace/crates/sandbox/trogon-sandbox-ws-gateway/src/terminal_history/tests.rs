use serde_json::json;

use super::{MAX_BYTES, TerminalHistory};

#[test]
fn detects_holes_without_replaying_seen_frames() {
    let mut history = TerminalHistory::default();
    for seq in [0, 1, 1, 4] {
        history.push(json!({"type":"data", "seq":seq, "data":"eA=="}));
    }
    let mut cursor = 2;
    assert_eq!(
        history.read(&mut cursor),
        vec![
            json!({"type":"resync","from_seq":4}),
            json!({"type":"data","seq":4,"data":"eA=="})
        ]
    );
    assert!(history.read(&mut cursor).is_empty());
}

#[test]
fn keeps_the_latest_chunk_even_when_larger_than_the_window() {
    let mut history = TerminalHistory::default();
    history.push(json!({"type":"data","seq":0,"data":"eA=="}));
    history.push(json!({"type":"data","seq":1,"data":"x".repeat(MAX_BYTES+1)}));
    let batch = history.read(&mut 0);
    assert_eq!(batch.len(), 2);
    assert_eq!(batch[0], json!({"type":"resync","from_seq":1}));
}
