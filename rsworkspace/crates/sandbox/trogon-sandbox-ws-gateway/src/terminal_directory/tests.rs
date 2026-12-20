use super::*;
use serde_json::json;

#[tokio::test]
async fn fresh_attachment_replays_retained_output_without_a_spurious_reset() {
    let mut history = TerminalHistory::default();
    for seq in 0..66 {
        history.push(json!({"type":"data", "seq":seq,"data":"eA=="}));
    }
    let (tx, mut rx) = mpsc::channel(128);
    let (_updates, reader) = watch::channel(history);
    let stop = CancellationToken::new();
    let _relay = relay(reader, "term".into(), None, tx, stop.clone());
    let first = rx.recv().await.map(|(_, frame)| frame);
    stop.cancel();
    assert_eq!(first, Some(json!({"type":"data","seq":2,"data":"eA=="})));
}
