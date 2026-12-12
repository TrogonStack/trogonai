use super::*;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

#[test]
fn readiness_across_uart_batches_preserves_the_next_marker() -> io::Result<()> {
    let mut ready = Marker::new("ready");
    assert_eq!(ready.match_end(b"not rea"), None);
    let output = b"dy> first";
    let end = ready
        .match_end(output)
        .ok_or_else(|| io::Error::other("missing readiness"))?;
    let mut expected = Marker::new("first line");
    assert_eq!(expected.match_end(&output[end..]), None);
    assert_eq!(expected.match_end(b" line\n"), Some(5));
    Ok(())
}

#[test]
fn saved_checkpoints_are_private_and_preserve_existing_destinations() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state");
    save(&path, b"first")?;
    assert!(matches!(save(&path, b"second"), Err(e) if e.kind() == io::ErrorKind::AlreadyExists));
    assert_eq!(std::fs::read(&path)?, b"first");
    #[cfg(unix)]
    {
        assert_eq!(std::fs::metadata(path)?.permissions().mode() & 0o777, 0o600);
    }
    Ok(())
}
