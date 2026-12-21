use std::fs;

use super::*;

#[test]
fn workspace_root_is_locked_and_revalidated_by_identity() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let parent = temp.path().canonicalize()?;
    let path = parent.join("slot");
    fs::create_dir(&path)?;
    let operator = File::open(&path)?;
    let expected = identity(&operator)?;
    let share = WorkspaceShare::open(&path, expected)?;
    assert_eq!(
        fs2::FileExt::try_lock_exclusive(&operator).err().map(|e| e.kind()),
        Some(io::ErrorKind::WouldBlock)
    );
    share.verify_path()?;

    fs::rename(&path, parent.join("previous-slot"))?;
    fs::create_dir(&path)?;
    assert_eq!(
        share.verify_path().err().map(|e| e.kind()),
        Some(io::ErrorKind::InvalidData)
    );
    assert_eq!(
        WorkspaceShare::open(&path, expected).err().map(|e| e.kind()),
        Some(io::ErrorKind::InvalidData)
    );

    drop(share);
    fs2::FileExt::try_lock_exclusive(&operator)?;
    Ok(())
}
