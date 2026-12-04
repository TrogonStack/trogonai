use super::*;

#[test]
fn boot_observation_decodes_valid_and_negative_pid_partial_categories() {
    for (bytes, process, task) in [
        ([1, 2, 2, 2, 0, 0, 0, 0], CurrentProc::PidOne, CurrentTask::Other),
        ([1, 2, 0, 2, 0, 0, 0, 0], CurrentProc::Unavailable, CurrentTask::Other),
        ([1, 2, 0, 1, 0, 0, 0, 0], CurrentProc::Unavailable, CurrentTask::Kernel),
    ] {
        let value = BootObservation::decode(i64::from_le_bytes(bytes));
        assert_eq!(value.status, ObservationStatus::Observed);
        assert_eq!(value.root, RootMount::ReadOnly);
        assert_eq!(value.proc, process);
        assert_eq!(value.task, task);
        assert_eq!(value.owner_refusal, Refusal::None);
    }
}

#[test]
fn boot_observation_rejects_version_reserved_enums_and_inconsistent_combinations() {
    for (index, byte, expected) in [
        (0, 2, ObservationStatus::InvalidVersion),
        (6, 1, ObservationStatus::InvalidReserved),
        (7, 1, ObservationStatus::InvalidReserved),
        (1, 4, ObservationStatus::InvalidEnum),
        (2, 4, ObservationStatus::InvalidEnum),
        (3, 3, ObservationStatus::InvalidEnum),
        (4, 21, ObservationStatus::InvalidEnum),
        (5, 21, ObservationStatus::InvalidEnum),
        (1, 0, ObservationStatus::InvalidCombination),
        (3, 0, ObservationStatus::InvalidCombination),
        (4, 1, ObservationStatus::InvalidCombination),
        (5, 1, ObservationStatus::InvalidCombination),
    ] {
        let mut bytes = [1, 2, 2, 2, 0, 0, 0, 0];
        bytes[index] = byte;
        assert_eq!(BootObservation::decode(i64::from_le_bytes(bytes)).status, expected);
    }
}

#[test]
fn boot_observation_all_finite_states_and_refusals_have_a_fixed_json_bound() -> Result<(), Box<dyn std::error::Error>> {
    let mut maximum = 0;
    for root in 0..=3 {
        for root_reason in 0..=20 {
            if (root == 0) != (root_reason != 0) {
                continue;
            }
            for proc in 0..=3 {
                for task in 0..=2 {
                    for owner_reason in 0..=20 {
                        if if owner_reason == 0 {
                            task == 0
                        } else {
                            proc != 0 || task != 0
                        } {
                            continue;
                        }
                        let bytes = [1, root, proc, task, root_reason, owner_reason, 0, 0];
                        let observation = BootObservation::decode(i64::from_le_bytes(bytes));
                        assert_eq!(observation.status, ObservationStatus::Observed);
                        let json = serde_json::to_string(&observation)?;
                        maximum = maximum.max(json.len());
                        assert!(json.len() <= BootObservation::MAX_JSON_BYTES);
                        assert!(!json.contains("word") && !json.contains("address") && !json.contains("bytes"));
                    }
                }
            }
        }
    }
    for status in [
        ObservationStatus::MissingExport,
        ObservationStatus::WrongSignature,
        ObservationStatus::InvalidVersion,
        ObservationStatus::InvalidEnum,
        ObservationStatus::InvalidReserved,
        ObservationStatus::InvalidCombination,
    ] {
        assert!(serde_json::to_string(&BootObservation::refused(status))?.len() <= BootObservation::MAX_JSON_BYTES);
    }
    assert_eq!(maximum, BootObservation::MAX_JSON_BYTES);
    Ok(())
}

#[test]
fn boot_observation_all_unknown_bytes_fail_without_raw_payload_serialization() -> Result<(), Box<dyn std::error::Error>>
{
    for (index, bound) in [(1, 3), (2, 3), (3, 2), (4, 20), (5, 20)] {
        for byte in bound + 1..=255 {
            let mut bytes = [1, 2, 2, 2, 0, 0, 0, 0];
            bytes[index] = byte;
            assert_eq!(
                BootObservation::decode(i64::from_le_bytes(bytes)).status,
                ObservationStatus::InvalidEnum
            );
        }
    }
    for byte in 0..=255 {
        let mut bytes = [1, 2, 2, 2, 0, 0, 0, 0];
        bytes[0] = byte;
        if byte != 1 {
            assert_eq!(
                BootObservation::decode(i64::from_le_bytes(bytes)).status,
                ObservationStatus::InvalidVersion
            );
        }
        if byte != 0 {
            for index in [6, 7] {
                let mut bytes = [1, 2, 2, 2, 0, 0, 0, 0];
                bytes[index] = byte;
                let value = BootObservation::decode(i64::from_le_bytes(bytes));
                assert_eq!(value.status, ObservationStatus::InvalidReserved);
                let json = serde_json::to_value(value)?;
                assert_eq!(json.as_object().ok_or("object")?.len(), 6);
                assert!(json.get("raw").is_none() && json.get("word").is_none());
            }
        }
    }
    Ok(())
}

#[test]
fn v2_decodes_finite_name_hints_and_refusals_with_v1_json_unchanged() -> Result<(), Box<dyn std::error::Error>> {
    for name in 1..=5 {
        let value = BootObservation::decode_v2(i64::from_le_bytes([2, 2, 2, 2, 0, 0, name, 0]));
        assert_eq!(value.status, ObservationStatus::Observed);
        assert!(value.name_hint.is_some());
        assert_eq!(value.name_refusal, Some(NameRefusal::None));
    }
    for reason in 3..=11 {
        let value = BootObservation::decode_v2(i64::from_le_bytes([2, 2, 2, 2, 0, 0, 0, reason]));
        assert_eq!(value.status, ObservationStatus::Observed);
    }
    for bytes in [
        [2, 0, 0, 0, 1, 1, 0, 1],
        [2, 2, 0, 2, 0, 0, 0, 2],
        [2, 2, 0, 0, 0, 7, 0, 2],
    ] {
        assert_eq!(
            BootObservation::decode_v2(i64::from_le_bytes(bytes)).status,
            ObservationStatus::Observed
        );
    }
    let json = serde_json::to_value(BootObservation::decode(i64::from_le_bytes([1, 2, 2, 2, 0, 0, 0, 0])))?;
    assert_eq!(json.as_object().ok_or("object")?.len(), 6);
    assert!(json.get("name_hint").is_none() && json.get("name_refusal").is_none());
    Ok(())
}

#[test]
fn v2_unknown_enum_and_inconsistent_owner_name_pairs_fail_closed() {
    for (index, bound) in [(6, 5), (7, 11)] {
        for value in bound + 1..=255 {
            let mut bytes = [2, 2, 2, 2, 0, 0, 1, 0];
            bytes[index] = value;
            assert_eq!(
                BootObservation::decode_v2(i64::from_le_bytes(bytes)).status,
                ObservationStatus::InvalidEnum
            );
        }
    }
    for bytes in [
        [2, 2, 2, 2, 0, 0, 0, 0],
        [2, 2, 2, 2, 0, 0, 1, 2],
        [2, 2, 2, 2, 0, 0, 0, 2],
        [2, 2, 0, 2, 0, 0, 1, 0],
        [2, 2, 0, 2, 0, 0, 0, 3],
        [2, 2, 2, 2, 0, 0, 0, 1],
    ] {
        assert_eq!(
            BootObservation::decode_v2(i64::from_le_bytes(bytes)).status,
            ObservationStatus::InvalidCombination
        );
    }
}

#[test]
fn v2_every_accepted_combination_has_finite_bounded_serialization() -> Result<(), Box<dyn std::error::Error>> {
    let mut maximum = 0;
    for root in 0..=3 {
        for rr in 0..=20 {
            for process in 0..=3 {
                for task in 0..=2 {
                    for owner in 0..=20 {
                        for name in 0..=5 {
                            for reason in 0..=11 {
                                let value = BootObservation::decode_v2(i64::from_le_bytes([
                                    2, root, process, task, rr, owner, name, reason,
                                ]));
                                if value.status == ObservationStatus::Observed {
                                    let json = serde_json::to_string(&value)?;
                                    maximum = maximum.max(json.len());
                                    assert!(json.len() <= BootObservation::MAX_V2_JSON_BYTES);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert_eq!(maximum, BootObservation::MAX_V2_JSON_BYTES);
    Ok(())
}
