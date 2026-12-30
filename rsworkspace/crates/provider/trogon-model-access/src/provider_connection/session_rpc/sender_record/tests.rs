use super::{OwnedRecord, Record};
use std::num::NonZeroU64;
use trogon_decider_runtime::StreamPosition;
use uuid::Uuid;

fn sample_record(inventory: u64) -> Record {
    Record {
        version: 1,
        reader: "reader".into(),
        plan: [9; 32],
        inventory: NonZeroU64::new(inventory).unwrap(),
        revision: StreamPosition::new(NonZeroU64::new(3).unwrap()),
        turn: *Uuid::from_u128(7).as_bytes(),
        reviewer: "reviewer".into(),
        request: "review-installed".into(),
        size: 4,
    }
}

fn sample_owned(assignment: u64, binding: u64) -> OwnedRecord {
    OwnedRecord {
        version: 2,
        binding: NonZeroU64::new(binding).unwrap(),
        record: sample_record(assignment),
    }
}

#[test]
fn v1_roundtrip_keeps_preissued_wire_shape() {
    let record = sample_record(11);
    let bytes = serde_json::to_vec(&record).unwrap();
    let parsed: Record = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed.version, 1);
    assert_eq!(parsed.inventory.get(), 11);
    assert_eq!(parsed.revision.as_u64(), 3);
    assert!(serde_json::from_slice::<OwnedRecord>(&bytes).is_err());
}

#[test]
fn v2_roundtrip_pins_assignment_and_binding() {
    let owned = sample_owned(11, 17);
    let bytes = serde_json::to_vec(&owned).unwrap();
    let parsed = OwnedRecord::parse(&bytes).unwrap();
    assert_eq!(parsed.version, 2);
    assert_eq!(parsed.binding.get(), 17);
    assert_eq!(parsed.record.version, 1);
    assert_eq!(parsed.record.inventory.get(), 11);
    assert!(serde_json::from_slice::<Record>(&bytes).is_err());
}

#[test]
fn exclusive_recall_rejects_changed_versions_extra_fields_and_zero_pins() {
    let original = serde_json::to_value(sample_owned(5, 9)).unwrap();
    for (path, value) in [
        ("/version", 1),
        ("/record/version", 2),
        ("/binding", 0),
        ("/record/inventory", 0),
    ] {
        let mut changed = original.clone();
        *changed.pointer_mut(path).unwrap() = value.into();
        assert!(OwnedRecord::parse(&serde_json::to_vec(&changed).unwrap()).is_err());
    }
    for path in ["", "/record"] {
        let mut changed = original.clone();
        changed.pointer_mut(path).unwrap()["extra"] = 1.into();
        assert!(OwnedRecord::parse(&serde_json::to_vec(&changed).unwrap()).is_err());
    }
}
