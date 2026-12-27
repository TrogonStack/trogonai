use std::fs::Permissions;
use std::os::unix::fs::{PermissionsExt as _, symlink};

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn a_missing_folder_is_made_for_this_account_alone() -> TestResult {
    let parent = tempfile::tempdir()?;
    let path = parent.path().join("state");
    PrivateDir::open(&path)?;
    assert_eq!(fs::metadata(&path)?.mode() & 0o777, 0o700);
    PrivateDir::open(&path)?;
    Ok(())
}

#[test]
fn a_folder_others_can_write_to_is_refused() -> TestResult {
    let parent = tempfile::tempdir()?;
    for mode in [0o770, 0o707] {
        let path = parent.path().join(format!("{mode:o}"));
        fs::create_dir(&path)?;
        fs::set_permissions(&path, Permissions::from_mode(mode))?;
        let opened = PrivateDir::open(&path);
        assert!(
            matches!(opened, Err(PrivateDirError::Shared(_))),
            "{mode:o}: {opened:?}"
        );
    }
    Ok(())
}

#[test]
fn a_link_to_a_folder_is_refused() -> TestResult {
    let parent = tempfile::tempdir()?;
    let (real, link) = (parent.path().join("real"), parent.path().join("link"));
    PrivateDir::open(&real)?;
    symlink(&real, &link)?;
    let opened = PrivateDir::open(&link);
    assert!(matches!(opened, Err(PrivateDirError::NotADirectory(_))), "{opened:?}");
    Ok(())
}

#[test]
fn a_folder_is_locked_for_as_long_as_its_host_holds_it() -> TestResult {
    let parent = tempfile::tempdir()?;
    let folder = PrivateDir::open(&parent.path().join("state"))?;
    let held = folder.lock()?;
    let second = folder.lock();
    assert!(matches!(second, Err(PrivateDirError::InUse(_))), "{second:?}");
    drop(held);
    folder.lock()?;
    Ok(())
}
