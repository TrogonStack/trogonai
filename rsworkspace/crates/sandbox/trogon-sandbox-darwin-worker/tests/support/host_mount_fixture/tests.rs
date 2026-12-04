#[test]
fn custody_publication_collision_leaves_no_pending_file() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let original = serde_json::json!({"generation":1});
    super::publish_custody_at(root.path(), "record.json", &original)?;
    assert!(super::publish_custody_at(root.path(), "record.json", &serde_json::json!({"generation":2})).is_err());
    assert_eq!(std::fs::read_dir(root.path())?.count(), 1);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&std::fs::read(root.path().join("record.json"))?)?,
        original
    );
    Ok(())
}
