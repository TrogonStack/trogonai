use serde_json::json;
use trogonai_base_proto::test_support::assert_message_write_errors;

use crate::{checkpoints_v1, state_v1, v1};

#[test]
fn scheduler_messages_propagate_write_errors_without_losing_sequence_presence() {
    assert_message_write_errors::<checkpoints_v1::ScheduleCheckpoint>(json!({
        "scheduleId": "backup", "lastAppliedStreamPosition": "9007199254740993"
    }));
    assert_message_write_errors::<state_v1::State>(json!({"lastOccurrenceSequence": "9007199254740993"}));
    assert_message_write_errors::<v1::ScheduleCompleted>(json!({
        "scheduleId": "backup", "lastOccurrenceSequence": "9007199254740993"
    }));
    assert_message_write_errors::<v1::ScheduleOccurrenceRecorded>(json!({
        "scheduleId": "backup", "occurrenceSequence": "9007199254740993",
        "occurrenceAt": "1970-01-01T00:00:10Z", "recordedAt": "1970-01-01T00:00:11Z"
    }));
    assert_message_write_errors::<v1::ScheduleOccurrenceScheduled>(json!({
        "scheduleId": "backup", "occurrenceSequence": "9007199254740993",
        "occurrenceAt": "1970-01-01T00:00:10Z", "scheduledAt": "1970-01-01T00:00:09Z"
    }));
}
