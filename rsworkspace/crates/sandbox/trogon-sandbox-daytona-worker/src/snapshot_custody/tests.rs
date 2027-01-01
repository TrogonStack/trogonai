use super::capture::Capture;
use super::constants::MAX_CAPTURES;
use super::custody_error::SnapshotCustodyError;
use super::record::{CustodyRecord, validate_name};
use crate::constants::MAX_SNAPSHOT_NAME_LEN as MAX_NAME_LEN;
use crate::daytona_api_snapshots::DaytonaProject;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const ORIGIN: &str = "origin-1";
const SOURCE: &str = "sbx-1";

fn record() -> CustodyRecord {
    CustodyRecord::new(
        ORIGIN,
        SOURCE,
        Some(DaytonaProject {
            organization: "org-1".into(),
            id: "prj-1".into(),
        }),
        false,
    )
}

#[test]
fn a_fresh_record_is_valid() -> TestResult {
    record().validate(ORIGIN, SOURCE)?;
    Ok(())
}

#[test]
fn a_record_for_another_source_or_origin_is_refused() {
    assert!(matches!(
        record().validate(ORIGIN, "sbx-2"),
        Err(SnapshotCustodyError::InvalidIdentity)
    ));
    assert!(matches!(
        record().validate("origin-2", SOURCE),
        Err(SnapshotCustodyError::InvalidIdentity)
    ));
}

#[test]
fn a_record_of_another_version_is_refused() -> TestResult {
    let mut value = serde_json::to_value(record())?;
    value["version"] = serde_json::json!(1);
    let parsed: CustodyRecord = serde_json::from_value(value)?;
    assert!(matches!(
        parsed.validate(ORIGIN, SOURCE),
        Err(SnapshotCustodyError::InvalidIdentity)
    ));
    Ok(())
}

#[test]
fn only_a_closed_record_without_captures_may_lack_a_project() -> TestResult {
    let fence = CustodyRecord::new(ORIGIN, SOURCE, None, true);
    fence.validate(ORIGIN, SOURCE)?;
    let open = CustodyRecord::new(ORIGIN, SOURCE, None, false);
    assert!(matches!(
        open.validate(ORIGIN, SOURCE),
        Err(SnapshotCustodyError::InvalidIdentity)
    ));
    let mut with_capture = CustodyRecord::new(ORIGIN, SOURCE, None, true);
    with_capture.captures.insert("snap".to_owned(), Capture::Intent);
    assert!(matches!(
        with_capture.validate(ORIGIN, SOURCE),
        Err(SnapshotCustodyError::InvalidIdentity)
    ));
    let empty = CustodyRecord::new(
        ORIGIN,
        SOURCE,
        Some(DaytonaProject {
            organization: "org-1".into(),
            id: String::new(),
        }),
        false,
    );
    assert!(matches!(
        empty.validate(ORIGIN, SOURCE),
        Err(SnapshotCustodyError::InvalidIdentity)
    ));
    Ok(())
}

#[test]
fn a_record_with_too_many_captures_is_refused() {
    let mut full = record();
    for index in 0..=MAX_CAPTURES {
        full.captures.insert(format!("image-{index}"), Capture::Intent);
    }
    assert!(matches!(
        full.validate(ORIGIN, SOURCE),
        Err(SnapshotCustodyError::InvalidIdentity)
    ));
}

#[test]
fn a_capture_may_be_unbound_bound_kept_or_deleted() -> TestResult {
    let mut value = record();
    value.captures.insert("a".to_owned(), Capture::Intent);
    value
        .captures
        .insert("b".to_owned(), Capture::Accepted { id: "id-b".into() });
    value
        .captures
        .insert("c".to_owned(), Capture::Observed { id: "id-c".into() });
    value
        .captures
        .insert("d".to_owned(), Capture::Kept { id: "id-d".into() });
    value
        .captures
        .insert("e".to_owned(), Capture::Deleted { id: "id-e".into() });
    value.validate(ORIGIN, SOURCE)?;
    Ok(())
}

#[test]
fn an_inconsistent_capture_is_refused() {
    for state in ["accepted", "observed", "kept", "deleted"] {
        assert!(serde_json::from_value::<Capture>(serde_json::json!({"state":state})).is_err());
    }
    let mut value = record();
    value.captures.insert("n".into(), Capture::Kept { id: String::new() });
    assert!(matches!(
        value.validate(ORIGIN, SOURCE),
        Err(SnapshotCustodyError::InvalidState)
    ));
}

#[test]
fn a_capture_named_unsafely_is_refused() {
    let mut value = record();
    value.captures.insert("a/b".to_owned(), Capture::Intent);
    assert!(matches!(
        value.validate(ORIGIN, SOURCE),
        Err(SnapshotCustodyError::InvalidName)
    ));
}

#[test]
fn names_are_short_path_steps() -> TestResult {
    for good in ["trogon-1", "a_b.c", "x"] {
        validate_name(good)?;
    }
    let too_long = "a".repeat(MAX_NAME_LEN + 1);
    for bad in [
        "",
        ".",
        "..",
        ".abc",
        "a/b",
        "a b",
        "a\u{e9}",
        "img_xyz",
        "snap-1",
        "search",
        "cache",
        too_long.as_str(),
    ] {
        assert!(
            matches!(validate_name(bad), Err(SnapshotCustodyError::InvalidName)),
            "{bad:?} must be refused"
        );
    }
    validate_name(&"a".repeat(MAX_NAME_LEN))?;
    Ok(())
}

#[test]
fn a_stored_record_with_unknown_fields_is_refused() -> TestResult {
    let mut value = serde_json::to_value(record())?;
    value["extra"] = serde_json::json!(true);
    assert!(serde_json::from_value::<CustodyRecord>(value).is_err());
    Ok(())
}

#[test]
fn a_v0_capture_cannot_authorize_a_v2_image_deletion() {
    assert!(serde_json::from_str::<Capture>(r#"{"id":"x","kept":false,"deleted":false}"#).is_err());
}
