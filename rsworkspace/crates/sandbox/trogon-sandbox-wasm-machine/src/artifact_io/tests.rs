use rustix::fs::{OFlags, fcntl_getfl};

use super::{open_artifact, read_limited};

#[test]
fn artifact_reader_opens_nonblocking_and_reads_regular_files() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("artifact");
    std::fs::write(&path, b"artifact")?;
    let file = open_artifact(&path)?;
    assert!(
        fcntl_getfl(&file)?.contains(OFlags::NONBLOCK),
        "artifact opens must return before validating the descriptor"
    );
    assert!(read_limited(&path, 8).is_ok_and(|bytes| bytes == b"artifact"));
    Ok(())
}
