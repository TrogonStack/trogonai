use super::*;
use proptest::prelude::*;

proptest! {
    #[test]
    fn every_uuid_round_trips_through_both_text_forms(bytes in any::<[u8; 16]>()) {
        let uuid = Uuid::from_bytes(bytes);
        let id = ScheduleId::from(uuid);

        prop_assert_eq!(id.to_string(), format!("schedule_{}", uuid.as_hyphenated()));
        prop_assert_eq!(id.storage_key(), uuid.as_simple().to_string());
        prop_assert_eq!(&ScheduleId::parse(&id.to_string()).unwrap(), &id);
        prop_assert_eq!(&ScheduleId::parse(&id.storage_key()).unwrap(), &id);
    }
}
