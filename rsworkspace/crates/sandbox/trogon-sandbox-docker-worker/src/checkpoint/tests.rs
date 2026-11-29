use super::*;

#[test]
fn extraction_rejects_link_entries() -> anyhow::Result<()> {
    let dir = checkpoint_scratch_dir()?;
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Symlink);
    header.set_size(0);
    header.set_mode(0o777);
    tar.append_link(&mut header, "checkpoint/linked", "../outside")?;
    let archive = gzip_checkpoint(&tar.into_inner()?)?;
    assert!(untar_checkpoint(&archive, dir.path()).is_err());
    assert!(dir.path().join("checkpoint/linked").symlink_metadata().is_err());
    Ok(())
}

#[test]
fn checkpoint_format_round_trip_and_unknown_version() -> anyhow::Result<()> {
    use super::format::CheckpointFormat;
    let mut annotations = BTreeMap::new();
    assert_eq!(CheckpointFormat::read(&annotations)?, CheckpointFormat::Processes);
    CheckpointFormat::WritableLayer.annotate(&mut annotations);
    assert_eq!(CheckpointFormat::read(&annotations)?, CheckpointFormat::WritableLayer);
    for version in annotations.values_mut() {
        *version = "unknown".into();
    }
    assert!(CheckpointFormat::read(&annotations).is_err());
    Ok(())
}
