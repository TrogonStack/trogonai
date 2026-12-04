use super::*;
#[test]
fn rejects_paths_and_missing_quiescence_field() {
    for id in [".", "../escape", "a/b", "", "file.img", "a:b"] {
        assert!(SnapshotId::try_from(id.to_owned()).is_err());
    }
    assert!(serde_json::from_str::<Request>(r#"{"op":"snapshot","id":"snap"}"#).is_err());
}
