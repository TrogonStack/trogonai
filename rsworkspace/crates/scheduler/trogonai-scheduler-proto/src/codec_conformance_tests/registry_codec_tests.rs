use buffa::type_registry::TypeRegistry;
use serde_json::json;
use trogonai_base_proto::google::r#type as calendar;
use trogonai_base_proto::test_support::assert_registered;

use crate::{checkpoints_v1, projections_v1, state_v1, v1};

macro_rules! schema_registry_contracts {
    ($name:ident, $schema:ident) => {
        mod $name {
            use super::*;
            use $schema as schema;

            #[test]
            fn package_registry_preserves_message_and_nested_type_urls() {
                let mut registry = TypeRegistry::new();
                schema::register_types(&mut registry);
                assert_registered::<schema::Schedule>(&registry, json!({"every": {"every": "60s"}}));
                assert_registered::<schema::schedule::At>(&registry, json!({"at": "2026-01-01T00:00:00Z"}));
                assert_registered::<schema::schedule::Every>(&registry, json!({"every": "60s"}));
                assert_registered::<schema::schedule::Cron>(&registry, json!({"expr": "0 9 * * *", "timezone": {"id": "UTC"}}));
                assert_registered::<schema::schedule::RRule>(&registry, json!({"rrule": "FREQ=DAILY"}));
                assert_registered::<schema::Delivery>(&registry, json!({"natsMessage": {"subject": "jobs.backup"}}));
                assert_registered::<schema::delivery::NatsMessage>(&registry, json!({"subject": "jobs.backup"}));
                assert_registered::<schema::delivery::nats_message::Source>(&registry, json!({"latestFromSubject": {"subject": "jobs.template"}}));
                assert_registered::<schema::delivery::nats_message::LatestFromSubject>(&registry, json!({"subject": "jobs.template"}));
                assert_registered::<schema::Message>(&registry, json!({"content": {"data": "aGk="}}));
                assert_registered::<schema::Header>(&registry, json!({"name": "region", "value": "west"}));
            }
        }
    };
}

schema_registry_contracts!(live_tests, v1);
schema_registry_contracts!(checkpoint_tests, checkpoints_v1);
schema_registry_contracts!(projection_tests, projections_v1);

#[test]
fn registered_calendar_state_and_storage_schemas_use_distinct_type_urls() {
    let mut registry = TypeRegistry::new();
    calendar::register_types(&mut registry);
    state_v1::register_types(&mut registry);
    checkpoints_v1::register_types(&mut registry);
    projections_v1::register_types(&mut registry);
    assert_registered::<calendar::DateTime>(&registry, json!({"year": 2026, "timeZone": {"id": "UTC"}}));
    assert_registered::<calendar::TimeZone>(&registry, json!({"id": "UTC", "version": "2025b"}));
    assert_registered::<state_v1::State>(&registry, json!({"state": "STATE_VALUE_PRESENT_ENABLED"}));
    assert_registered::<checkpoints_v1::ScheduleCheckpoint>(&registry, json!({"scheduleId": "backup"}));
    assert_registered::<projections_v1::ScheduleProjection>(&registry, json!({"scheduleId": "backup"}));
    assert_registered::<projections_v1::ScheduleStatus>(&registry, json!({"scheduled": {}}));
    assert_registered::<projections_v1::schedule_status::Scheduled>(&registry, json!({}));
    assert_registered::<projections_v1::schedule_status::Paused>(&registry, json!({}));
}
