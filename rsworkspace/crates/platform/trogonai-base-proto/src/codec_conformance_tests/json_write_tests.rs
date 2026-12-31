use serde_json::json;

use crate::test_support::assert_message_write_errors;

#[test]
fn civil_datetime_propagate_write_errors_in_every_coordinate() {
    assert_message_write_errors::<crate::google::r#type::DateTime>(json!({
        "year": 2026, "month": 9, "day": 5, "hours": 11,
        "minutes": 12, "seconds": 13, "nanos": 123456789,
        "timeZone": {"id": "UTC"}
    }));
}

#[test]
fn error_details_preserve_transport_write_failures() {
    assert_message_write_errors::<crate::google::rpc::quota_failure::Violation>(json!({
        "quotaValue": "9007199254740993", "futureQuotaValue": "9007199254740994"
    }));
    assert_message_write_errors::<crate::google::rpc::Status>(json!({
        "code": 5, "message": "schedule missing",
        "details": [{"@type": crate::google::rpc::ErrorInfo::TYPE_URL, "value": "CgF4"}]
    }));
}

#[test]
fn decider_messages_propagate_write_errors_in_revision_and_position() {
    assert_message_write_errors::<crate::trogonai::decider::v1::DecideRequest>(json!({
        "command": {}, "commandId": "command-7", "expectedRevision": "9007199254740993"
    }));
    assert_message_write_errors::<crate::trogonai::decider::v1::DecideResponse>(json!({
        "streamPosition": "9007199254740993"
    }));
}
