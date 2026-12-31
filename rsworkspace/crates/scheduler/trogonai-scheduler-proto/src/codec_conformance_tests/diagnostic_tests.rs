use serde_json::json;
use trogonai_base_proto::test_support::assert_diagnostic;

use crate::{checkpoints_v1, projections_v1, state_v1, v1};

macro_rules! schema_diagnostic_contracts {
    ($name:ident, $schema:ident) => {
        mod $name {
            use super::*;
            use $schema as schema;

            #[test]
            fn schedule_diagnostics_identify_timing_and_delivery_variants() {
                for (schedule, fields) in [
                    (json!({"at": {"at": "2026-01-01T00:00:00Z"}}),
                        vec!["Schedule", "At", "seconds: 1767225600"]),
                    (json!({"every": {"every": "60s"}}), vec!["Schedule", "Every", "seconds: 60"]),
                    (json!({"cron": {"expr": "0 9 * * *", "timezone": {"id": "UTC"}}}),
                        vec!["Schedule", "Cron", "expr: \"0 9 * * *\"", "id: \"UTC\""]),
                    (json!({"rrule": {"dtstart": "2026-01-01T00:00:00Z", "rrule": "FREQ=DAILY",
                        "timezone": {"id": "UTC"}, "rdate": ["2026-01-02T00:00:00Z"],
                        "exdate": ["2026-01-03T00:00:00Z"]}}),
                        vec!["Schedule", "RRule", "rrule: \"FREQ=DAILY\"", "rdate:", "exdate:", "id: \"UTC\""]),
                ] {
                    assert_diagnostic::<schema::Schedule>(schedule, &fields);
                }
                assert_diagnostic::<schema::Delivery>(json!({"natsMessage": {"subject": "jobs.backup",
                    "ttl": "30s", "source": {"latestFromSubject": {"subject": "jobs.template"}}}}),
                    &["Delivery", "NatsMessage", "subject: \"jobs.backup\"", "seconds: 30",
                        "LatestFromSubject", "subject: \"jobs.template\""]);
                assert_diagnostic::<schema::Message>(json!({"content": {"contentType": "text/plain", "data": "aGk="},
                    "headers": [{"name": "region", "value": "west"}]}),
                    &["Message", "Content", "content_type: \"text/plain\"", "Header", "name: \"region\"", "value: \"west\""]);
            }
        }
    };
}

schema_diagnostic_contracts!(live_tests, v1);
schema_diagnostic_contracts!(checkpoint_tests, checkpoints_v1);
schema_diagnostic_contracts!(projection_tests, projections_v1);

#[test]
fn lifecycle_diagnostics_retain_event_type_and_schedule_identity() {
    for (event, variant) in [
        (
            json!({"scheduleCreated": {"scheduleId": "backup", "status": {"scheduled": {}}}}),
            "ScheduleCreated",
        ),
        (json!({"schedulePaused": {"scheduleId": "backup"}}), "SchedulePaused"),
        (json!({"scheduleResumed": {"scheduleId": "backup"}}), "ScheduleResumed"),
        (json!({"scheduleRemoved": {"scheduleId": "backup"}}), "ScheduleRemoved"),
        (
            json!({"scheduleOccurrenceScheduled": {"scheduleId": "backup", "occurrenceSequence": "7"}}),
            "ScheduleOccurrenceScheduled",
        ),
        (
            json!({"scheduleOccurrenceRecorded": {"scheduleId": "backup", "occurrenceSequence": "7"}}),
            "ScheduleOccurrenceRecorded",
        ),
        (
            json!({"scheduleCompleted": {"scheduleId": "backup", "lastOccurrenceSequence": "7"}}),
            "ScheduleCompleted",
        ),
    ] {
        assert_diagnostic::<v1::ScheduleEvent>(event, &["ScheduleEvent", variant, "schedule_id: \"backup\""]);
    }
    assert_diagnostic::<v1::CreateSchedule>(
        json!({"scheduleId": "backup", "status": {"paused": {}}}),
        &["CreateSchedule", "schedule_id: \"backup\"", "ScheduleStatus", "Paused"],
    );
    assert_diagnostic::<v1::PauseSchedule>(
        json!({"scheduleId": "backup"}),
        &["PauseSchedule", "schedule_id: \"backup\""],
    );
    assert_diagnostic::<v1::ResumeSchedule>(
        json!({"scheduleId": "backup"}),
        &["ResumeSchedule", "schedule_id: \"backup\""],
    );
    assert_diagnostic::<v1::RemoveSchedule>(
        json!({"scheduleId": "backup"}),
        &["RemoveSchedule", "schedule_id: \"backup\""],
    );
    assert_diagnostic::<projections_v1::ScheduleProjection>(
        json!({"scheduleId": "backup", "status": {"scheduled": {}}, "completed": false}),
        &[
            "ScheduleProjection",
            "schedule_id: \"backup\"",
            "Scheduled",
            "completed: Some(false)",
        ],
    );
    assert_diagnostic::<projections_v1::ScheduleStatus>(json!({"paused": {}}), &["ScheduleStatus", "Paused"]);
    assert_diagnostic::<checkpoints_v1::ScheduleCheckpoint>(
        json!({"scheduleId": "backup", "status": "SCHEDULE_CHECKPOINT_STATUS_PAUSED",
        "lastAppliedStreamPosition": "7", "lastAppliedEventId": "event-7", "lastOutcome": "RECONCILE_OUTCOME_STORED_PAUSED"}),
        &[
            "ScheduleCheckpoint",
            "schedule_id: Some(\"backup\")",
            "SCHEDULE_CHECKPOINT_STATUS_PAUSED",
            "last_applied_stream_position: Some(7)",
            "last_applied_event_id: Some(\"event-7\")",
            "RECONCILE_OUTCOME_STORED_PAUSED",
        ],
    );
    assert_diagnostic::<state_v1::State>(
        json!({"state": "STATE_VALUE_PRESENT_ENABLED", "lastOccurrenceSequence": "7", "completed": false}),
        &[
            "State",
            "STATE_VALUE_PRESENT_ENABLED",
            "last_occurrence_sequence: Some(7)",
            "completed: Some(false)",
        ],
    );
}
