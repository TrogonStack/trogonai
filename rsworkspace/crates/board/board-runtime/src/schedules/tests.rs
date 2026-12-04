use super::ScheduleTimerPayload;

#[test]
fn legacy_timer_payload_bytes_remain_stable_for_retry_matching() -> Result<(), serde_json::Error> {
    let payload = ScheduleTimerPayload {
        board: "board-id",
        schedule: "schedule-id",
        due_at_ms: 123,
    };
    assert_eq!(
        serde_json::to_string(&payload)?,
        r#"{"board":"board-id","schedule":"schedule-id","due_at_ms":123}"#,
    );
    Ok(())
}
