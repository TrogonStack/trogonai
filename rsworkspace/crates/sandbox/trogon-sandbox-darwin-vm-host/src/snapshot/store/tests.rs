use super::*;
#[test]
fn cannot_overwrite_another_hosts_copy() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::set_permissions(dir.path(), Permissions::from_mode(0o700))?;
    let source = dir.path().join("root");
    std::fs::write(&source, b"parent")?;
    let id = SnapshotId::try_from("receipt".to_owned()).map_err(io::Error::other)?;
    let mut owner = Store::new(dir.path())?;
    owner.capture(&id, &source)?;
    std::fs::write(&source, b"child")?;
    assert!(owner.already_saved(&id));
    let mut other = Store::new(dir.path())?;
    assert!(!other.already_saved(&id));
    assert!(matches!(other.capture(&id, &source), Err(err) if err.kind() == io::ErrorKind::AlreadyExists));
    assert_eq!(std::fs::read(owner.path(&id))?, b"parent");
    Ok(())
}
