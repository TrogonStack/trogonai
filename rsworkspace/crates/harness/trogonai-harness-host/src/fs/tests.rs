use super::*;

#[test]
fn a_host_with_no_filesystem_says_so_rather_than_failing_obscurely() {
    let read = futures_executor::block_on(NoFileSystem.read(Path::new("/tmp/trogonai.txt")));
    assert!(matches!(read.err(), Some(FsError::Unsupported)));
}

#[test]
fn a_host_with_no_filesystem_reports_nothing_as_existing() {
    let exists = futures_executor::block_on(NoFileSystem.exists(Path::new("/tmp/trogonai.txt")));
    assert!(!exists);
}
