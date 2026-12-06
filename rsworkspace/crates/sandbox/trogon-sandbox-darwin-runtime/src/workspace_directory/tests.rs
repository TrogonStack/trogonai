use std::fs;

use super::*;

#[test]
fn a_slot_can_be_replaced_between_mounts_but_is_locked_during_launch() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let parent = WorkspaceDirectory::open(&temp.path().canonicalize()?)?;
    let slot = parent.path().join("slot");
    fs::create_dir(&slot)?;

    let mount = parent.lock_child(&slot)?;
    let previous = mount.identity()?;
    let cleanup = File::open(&slot)?;
    assert_eq!(
        fs2::FileExt::try_lock_exclusive(&cleanup).err().map(|e| e.kind()),
        Some(io::ErrorKind::WouldBlock)
    );

    drop(mount);
    fs2::FileExt::try_lock_exclusive(&cleanup)?;
    fs::rename(&slot, parent.path().join("previous-slot"))?;
    fs::create_dir(&slot)?;
    assert_ne!(parent.lock_child(&slot)?.identity()?, previous);
    Ok(())
}

#[test]
fn a_granted_parent_must_remain_the_same_directory() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let parent_path = root.join("workspaces");
    let slot = parent_path.join("slot");
    fs::create_dir_all(&slot)?;
    let parent = WorkspaceDirectory::open(&parent_path)?;

    fs::rename(&parent_path, root.join("previous-workspaces"))?;
    fs::create_dir_all(&slot)?;
    assert_eq!(
        parent.lock_child(&slot).err().map(|e| e.kind()),
        Some(io::ErrorKind::InvalidData)
    );
    Ok(())
}
