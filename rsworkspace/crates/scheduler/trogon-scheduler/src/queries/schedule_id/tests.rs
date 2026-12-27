use super::*;

#[test]
fn rejects_empty_schedule_id() {
    assert!(ScheduleId::parse("").is_err());
}

#[test]
fn only_a_recorded_id_may_be_a_bare_uuid() {
    let bare = "0198fa2f6d0a7b1a8cf9f762e73a1c13";
    let id = ScheduleId::parse("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c13").unwrap();
    assert_eq!(ScheduleId::from_recorded(bare).unwrap(), id);
    assert!(ScheduleId::parse(bare).is_err());
    assert!(bare.parse::<ScheduleId>().is_err());
    assert!(serde_json::from_str::<ScheduleId>(&format!("\"{bare}\"")).is_err());
}

#[test]
fn from_str_matches_parse() {
    let raw = "sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c13";
    assert_eq!(raw.parse::<ScheduleId>().unwrap(), ScheduleId::parse(raw).unwrap());
    assert!("".parse::<ScheduleId>().is_err());
}

#[test]
fn display_renders_the_object_id_and_storage_key_the_bare_uuid() {
    let id = ScheduleId::parse("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c13").unwrap();
    assert_eq!(id.to_string(), "sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c13");
    assert_eq!(id.storage_key(), "0198fa2f6d0a7b1a8cf9f762e73a1c13");
}

#[test]
fn error_display_and_source_delegate_to_domain() {
    let error = ScheduleId::parse("").unwrap_err();
    assert!(!error.to_string().is_empty());
    assert!(std::error::Error::source(&error).is_some());
}

#[test]
fn serde_round_trips_through_string() {
    let id = ScheduleId::parse("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c13").unwrap();
    let json = serde_json::to_string(&id).unwrap();
    assert_eq!(json, format!("\"{id}\""));
    let decoded: ScheduleId = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, id);
}

#[test]
fn deserialize_rejects_invalid_id() {
    assert!(serde_json::from_str::<ScheduleId>("\"\"").is_err());
}
