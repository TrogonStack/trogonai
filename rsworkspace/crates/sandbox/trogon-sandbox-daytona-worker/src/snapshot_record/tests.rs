use crate::{SnapshotRecord, SnapshotState};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn a_captured_image_reads_its_size_in_bytes_and_readiness() -> TestResult {
    let record: SnapshotRecord = serde_json::from_str(
        r#"{"id":"img_1","name":"n","status":"ready","bytes":42,"origin":"capture","platform":false,"anonymous":false}"#,
    )?;
    assert_eq!(record.size, Some(42));
    assert_eq!(record.state, SnapshotState::Active);
    Ok(())
}

#[test]
fn a_snapshot_without_an_id_or_name_is_refused() {
    for (id, name) in [("", "n"), ("img_1", "")] {
        let record = serde_json::json!({
            "id": id, "name":name, "status":"ready", "origin":"capture", "platform":false, "anonymous":false
        });
        assert!(serde_json::from_value::<SnapshotRecord>(record).is_err());
    }
}

#[test]
fn only_a_failed_image_is_terminal() -> TestResult {
    for (state, failed) in [
        ("failed", true),
        ("pending", false),
        ("ready", false),
        ("brand_new", false),
    ] {
        let parsed: SnapshotState = serde_json::from_str(&format!("\"{state}\""))?;
        assert_eq!(parsed.is_failed(), failed, "{state}");
    }
    Ok(())
}
