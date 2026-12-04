use super::SnapshotRequest;
use serde_json::json;

#[test]
fn capture_requests_preserve_the_vm_host_control_protocol() -> Result<(), serde_json::Error> {
    let request = SnapshotRequest::Snapshot {
        id: "retained",
        guest_synced: true,
    };
    assert_eq!(
        serde_json::to_value(request)?,
        json!({"op":"snapshot","id":"retained","guest_synced":true})
    );
    Ok(())
}
