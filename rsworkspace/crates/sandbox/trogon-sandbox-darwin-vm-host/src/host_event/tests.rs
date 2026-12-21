use super::HostEvent;
use serde_json::json;

#[test]
fn event_records_preserve_the_runtime_control_protocol() -> Result<(), serde_json::Error> {
    for (event, expected) in [
        (
            HostEvent::Running { control_port: 8110 },
            json!({"state":"running","control_port":8110}),
        ),
        (HostEvent::Stopped, json!({"state":"stopped"})),
        (
            HostEvent::SnapshotSaved { id: "retained" },
            json!({"state":"snapshot_saved","id":"retained"}),
        ),
        (
            HostEvent::SnapshotRefused {
                id: "retained",
                reason: "guest_busy",
            },
            json!({"state":"snapshot_refused","id":"retained","reason":"guest_busy"}),
        ),
    ] {
        assert_eq!(serde_json::to_value(event)?, expected);
    }
    Ok(())
}
