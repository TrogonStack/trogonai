use std::fmt::Debug;

use buffa::Enumeration;
use buffa::json_helpers::ProtoElemJson;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use super::assert_proto_sequence;
use crate::scheduler::schedules::checkpoints_v1::{ReconcileOutcome as Outcome, ScheduleCheckpointStatus as Status};
use crate::scheduler::schedules::state_v1::StateValue as State;

fn assert_enum_contract<E>(variants: &[(E, i32, &str)])
where
    E: Enumeration + Serialize + DeserializeOwned + PartialEq + Debug + Copy + Default + ProtoElemJson + 'static,
{
    let expected_values: Vec<E> = variants.iter().map(|&(value, _, _)| value).collect();
    assert_eq!(E::values(), expected_values);
    assert_proto_sequence(
        expected_values,
        json!(variants.iter().map(|&(_, _, name)| name).collect::<Vec<_>>()),
    );
    for &(variant, number, name) in variants {
        assert_eq!(variant.to_i32(), number);
        assert_eq!(variant.proto_name(), name);
        assert_eq!(E::from_i32(number), Some(variant));
        assert_eq!(E::from_proto_name(name), Some(variant));
        assert_eq!(serde_json::to_value(variant).expect("enum JSON"), json!(name));
        assert_eq!(serde_json::from_value::<E>(json!(name)).expect("named enum"), variant);
        assert_eq!(
            serde_json::from_value::<E>(json!(number)).expect("numeric enum"),
            variant
        );
        let signed = serde::de::value::I64Deserializer::<serde::de::value::Error>::new(i64::from(number));
        assert_eq!(E::deserialize(signed).expect("signed numeric enum"), variant);
    }
    assert_eq!(
        serde_json::from_value::<E>(json!(null)).expect("null enum default"),
        E::default()
    );
    for value in [
        json!(-1),
        json!(100),
        json!(i64::MIN),
        json!(u64::MAX),
        json!("UNKNOWN_VALUE"),
        json!(true),
        json!([]),
    ] {
        assert!(
            serde_json::from_value::<E>(value.clone()).is_err(),
            "invalid closed enum {value}"
        );
    }
    assert_eq!(E::from_i32(-1), None);
    assert_eq!(E::from_proto_name("UNKNOWN_VALUE"), None);
}

#[test]
fn checkpoint_enum_numbers_and_names_are_stable() {
    assert_enum_contract(&[
        (Status::Unspecified, 0, "SCHEDULE_CHECKPOINT_STATUS_UNSPECIFIED"),
        (Status::Scheduled, 1, "SCHEDULE_CHECKPOINT_STATUS_SCHEDULED"),
        (Status::Paused, 2, "SCHEDULE_CHECKPOINT_STATUS_PAUSED"),
        (Status::Removed, 3, "SCHEDULE_CHECKPOINT_STATUS_REMOVED"),
        (Status::Unsupported, 4, "SCHEDULE_CHECKPOINT_STATUS_UNSUPPORTED"),
        (Status::Expired, 5, "SCHEDULE_CHECKPOINT_STATUS_EXPIRED"),
    ]);
    assert_enum_contract(&[
        (Outcome::Unspecified, 0, "RECONCILE_OUTCOME_UNSPECIFIED"),
        (Outcome::Published, 1, "RECONCILE_OUTCOME_PUBLISHED"),
        (Outcome::Purged, 2, "RECONCILE_OUTCOME_PURGED"),
        (Outcome::StoredPaused, 3, "RECONCILE_OUTCOME_STORED_PAUSED"),
        (Outcome::Unsupported, 4, "RECONCILE_OUTCOME_UNSUPPORTED"),
        (Outcome::Expired, 5, "RECONCILE_OUTCOME_EXPIRED"),
        (Outcome::DuplicateStale, 6, "RECONCILE_OUTCOME_DUPLICATE_STALE"),
    ]);
}

#[test]
fn state_enum_numbers_and_names_are_stable() {
    assert_enum_contract(&[
        (State::Unspecified, 0, "STATE_VALUE_UNSPECIFIED"),
        (State::Missing, 1, "STATE_VALUE_MISSING"),
        (State::PresentEnabled, 2, "STATE_VALUE_PRESENT_ENABLED"),
        (State::PresentDisabled, 3, "STATE_VALUE_PRESENT_DISABLED"),
        (State::Deleted, 4, "STATE_VALUE_DELETED"),
    ]);
}
