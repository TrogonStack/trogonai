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
