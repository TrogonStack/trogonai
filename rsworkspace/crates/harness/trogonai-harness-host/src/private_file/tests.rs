use super::*;

#[test]
fn a_memory_private_file_store_reports_back_what_was_written() {
    let store = MemoryPrivateFiles::new();
    let path = Path::new("/var/lib/trogonai/backend.config");
    assert_eq!(None, store.written(path));

    futures_executor::block_on(store.write(path, b"first")).expect("writes");
    assert_eq!(Some(b"first".to_vec()), store.written(path));

    futures_executor::block_on(store.write(path, b"second")).expect("writes");
    assert_eq!(Some(b"second".to_vec()), store.written(path));
}

#[test]
fn a_host_with_nothing_to_restrict_says_so_rather_than_failing_obscurely() {
    let written = futures_executor::block_on(NoPrivateFiles.write(Path::new("/tmp/trogonai-backend.config"), b"{}"));
    assert_eq!(written.err(), Some(PrivateFileError::Unsupported));
}

#[test]
fn a_host_with_nothing_to_restrict_refuses_an_exclusive_create_too() {
    let created =
        futures_executor::block_on(NoPrivateFiles.create_exclusive(Path::new("/tmp/trogonai-backend.config"), b"{}"));
    assert_eq!(created.err(), Some(PrivateFileError::Unsupported));
}

#[test]
fn an_exclusive_create_succeeds_only_when_nothing_is_there_yet() {
    let store = MemoryPrivateFiles::new();
    let path = Path::new("/run/trogonai/bootstrap");

    futures_executor::block_on(store.create_exclusive(path, b"first")).expect("nothing was there yet");
    assert_eq!(Some(b"first".to_vec()), store.written(path));

    let second = futures_executor::block_on(store.create_exclusive(path, b"second"));
    assert!(second.is_err(), "a file already at that path is not clobbered");
    assert_eq!(Some(b"first".to_vec()), store.written(path));
}
