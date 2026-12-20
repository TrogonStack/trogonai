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
    let _relay = relay(reader, "term".into(), None, tx, false, stop.clone());
    let first = rx.recv().await.map(|(_, frame)| frame);
    stop.cancel();
    assert_eq!(first, Some(json!({"type":"data","seq":2,"data":"eA=="})));
}

#[tokio::test]
async fn viewer_finishes_after_retained_output_when_history_closes_without_exit() {
    let (updates, reader) = watch::channel(TerminalHistory::default());
    let (tx, mut rx) = mpsc::channel(4);
    let mut viewer = relay(
        reader.clone(),
        "term".into(),
        None,
        tx.clone(),
        true,
        CancellationToken::new(),
    );
    let mut writer = relay(reader, "writer".into(), None, tx, false, CancellationToken::new());
    updates.send_modify(|history| history.push(json!({"type":"data","seq":0,"data":"eA=="})));
    drop(updates);
    assert_eq!(viewer.wait_for_exit().await, Ok(()));
    assert_eq!(
        writer.wait_for_exit().await,
        Err(crate::TerminalDrainError::ForwarderStopped)
    );
    let mut frames = Vec::new();
    while let Some((id, frame)) = rx.recv().await {
        if id == "term" {
            frames.push(frame);
        }
    }
    assert_eq!(
        frames,
        vec![
            json!({"type":"data","seq":0,"data":"eA=="}),
            json!({"type":"exit","seq":1})
        ]
    );
}
