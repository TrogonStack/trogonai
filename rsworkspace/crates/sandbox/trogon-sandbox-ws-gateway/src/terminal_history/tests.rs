use serde_json::json;

use super::{MAX_BYTES, TerminalHistory};

#[test]
fn detects_holes_without_replaying_seen_frames() {
    let mut history = TerminalHistory::default();
    for seq in [0, 1, 1, 4] {
        history.push(json!({"type":"data", "seq":seq, "data":"eA=="}));
    }
    let mut reset_seen = None;
    let mut cursor = 2;
    assert_eq!(
        history.read(&mut cursor, &mut reset_seen),
        vec![
            json!({"type":"resync","from_seq":4}),
            json!({"type":"data","seq":4,"data":"eA=="})
        ]
    );
    assert!(history.read(&mut cursor, &mut reset_seen).is_empty());
}

#[test]
fn keeps_the_latest_chunk_even_when_larger_than_the_window() {
    let mut history = TerminalHistory::default();
    history.push(json!({"type":"data","seq":0,"data":"eA=="}));
    history.push(json!({"type":"data","seq":1,"data":"x".repeat(MAX_BYTES+1)}));
    let batch = history.read(&mut 0, &mut None);
    assert_eq!(batch.len(), 2);
    assert_eq!(batch[0], json!({"type":"resync","from_seq":1}));
}

#[test]
fn a_worker_gap_without_retained_bytes_is_visible_even_before_live_output() {
    let mut history = TerminalHistory::recovered(Some(4));
    let mut reset_seen = None;
    let mut cursor = history.start(Some(4));
    history.push(json!({"type":"resync","from_seq":9}));
    assert_eq!(
        history.read(&mut cursor, &mut reset_seen),
        vec![json!({"type":"resync","from_seq":9})]
    );
    assert!(history.read(&mut cursor, &mut reset_seen).is_empty());
    history.push(json!({"type":"data","seq":9,"data":"eA=="}));
    assert_eq!(
        history.read(&mut cursor, &mut reset_seen),
        vec![json!({"type":"data","seq":9,"data":"eA=="})]
    );
}

#[test]
fn a_trimmed_frame_resets_even_when_its_sequence_is_contiguous() {
    let mut history = TerminalHistory::recovered(Some(2));
    let mut cursor = history.start(Some(2));
    let mut reset_seen = None;
    history.push(json!({"type":"resync","from_seq":3}));
    assert_eq!(
        history.read(&mut cursor, &mut reset_seen),
        vec![json!({"type":"resync","from_seq":3})]
    );
    history.push(json!({"type":"data","seq":3,"data":"eA=="}));
    assert_eq!(
        history.read(&mut cursor, &mut reset_seen),
        vec![json!({"type":"data","seq":3,"data":"eA=="})]
    );
}
