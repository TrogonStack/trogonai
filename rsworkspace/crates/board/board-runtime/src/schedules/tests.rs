use super::DueOccurrence;

#[test]
fn timer_payload_bytes_remain_stable_for_retry_matching() -> Result<(), serde_json::Error> {
    let payload = DueOccurrence {
        board: "board-id".into(),
        schedule: "schedule-id".into(),
        due_at_ms: 123,
    };
    assert_eq!(
        serde_json::to_string(&payload)?,
        r#"{"board":"board-id","schedule":"schedule-id","due_at_ms":123}"#,
    );
    Ok(())
}
