use std::os::unix::fs::PermissionsExt;

use super::*;

#[tokio::test]
async fn socket_directory_admits_one_owner_and_cleans_only_stale_sockets() -> Result<()> {
    let directory = tempfile::tempdir_in(Path::new("/tmp").canonicalize()?)?;
    let path = directory.path();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
    assert!(open_socket_directory(path).is_err());

    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    let stale = path.join("00000000000000000000000000000000.sock");
    let other = path.join("11111111111111111111111111111111.sock");
    drop(UnixListener::bind(&stale)?);
    fs::write(&other, b"fixture")?;
    let owner = open_socket_directory(path)?;
    assert!(!stale.exists());
    assert_eq!(fs::read(other)?, b"fixture");
    assert!(open_socket_directory(path).is_err());
    owner.unlock()?;
    drop(owner);
    open_socket_directory(path)?;
    Ok(())
}
