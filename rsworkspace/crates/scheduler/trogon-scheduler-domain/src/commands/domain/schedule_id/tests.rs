use super::*;

const ID: &str = "schedule_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45";
const STORAGE_KEY: &str = "0198fa2f6d0a7b1a8cf9f762e73a1c45";

#[test]
fn accepts_and_normalizes_object_ids_and_uuid_text() {
    for (raw, expected) in [
        (ID, ID),
        ("schedule_0198FA2F-6D0A-7B1A-8CF9-F762E73A1C45", ID),
        (STORAGE_KEY, ID),
        ("0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45", ID),
        ("0198FA2F-6D0A-7B1A-8CF9-F762E73A1C45", ID),
        (
            "0198fa2f6d0a4b1a7cf9f762e73a1c45",
            "schedule_0198fa2f-6d0a-4b1a-7cf9-f762e73a1c45",
        ),
    ] {
        assert_eq!(ScheduleId::parse(raw).unwrap().to_string(), expected);
    }
}

#[test]
fn rejects_other_resource_types_and_non_uuid_text() {
    for (raw, source) in [
        ("", ParseError::InvalidPrefix),
        ("backup", ParseError::InvalidPrefix),
        ("0198fa2f6d0a7b1a8cf9f762e73a1c4g", ParseError::InvalidPrefix),
        ("sch_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45", ParseError::InvalidPrefix),
        (
            "Schedule_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45",
            ParseError::InvalidPrefix,
        ),
        ("schedule_", ParseError::EmptyValue),
        ("schedule_backup", ParseError::InvalidValue),
        (
            "schedule_schedule_0198fa2f-6d0a-7b1a-8cf9-f762e73a1c45",
            ParseError::InvalidValue,
        ),
    ] {
        let error = ScheduleId::parse(raw).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!("schedule id '{raw}' is invalid: must be 'schedule_<uuid>' or a UUID")
        );
        assert_eq!(
            std::error::Error::source(&error).and_then(|source| source.downcast_ref()),
            Some(&source),
            "{raw}"
        );
    }
}

#[test]
fn from_str_requires_the_object_id_form() {
    assert_eq!(ID.parse::<ScheduleId>().unwrap(), ScheduleId::parse(ID).unwrap());
    assert_eq!(
        STORAGE_KEY.parse::<ScheduleId>().unwrap_err(),
        ParseError::InvalidPrefix
    );
}

#[test]
fn keeps_the_uuid_and_its_storage_key() {
    let id = ScheduleId::parse(ID).unwrap();
    let uuid = Uuid::parse_str(STORAGE_KEY).unwrap();

    assert_eq!(*id.as_uuid(), uuid);
    assert_eq!(ScheduleId::from(uuid), id);
    assert_eq!(id.storage_key(), STORAGE_KEY);
}

mod prop_tests;
