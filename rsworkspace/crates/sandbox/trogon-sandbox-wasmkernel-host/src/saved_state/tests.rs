use std::os::unix::fs::symlink;

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn a_link_in_the_state_folder_is_not_written_through() -> TestResult {
    let root = tempfile::tempdir()?;
    let (saved, victim) = (root.path().join("saved"), root.path().join("victim"));
    fs::write(&saved, "a saved state")?;
    fs::write(&victim, "untouched")?;
    let state_dir = PrivateDir::open(&root.path().join("state"))?;
    symlink(&victim, state_dir.path().join("restore.kwsnap.zst"))?;
    let digest = Digest::from_sha256(Sha256::digest("a saved state").into());
    let loaded = load(&saved, &digest, 512, &state_dir);
    assert!(
        matches!(&loaded, Err(SavedStateError::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists),
        "{:?}",
        loaded.err()
    );
    assert_eq!(fs::read_to_string(&victim)?, "untouched");
    Ok(())
}
