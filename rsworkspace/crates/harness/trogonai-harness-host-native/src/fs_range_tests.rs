use super::*;

use crate::scratch::TempTree;
use futures_executor::block_on;
use trogonai_harness_host::FileReadLimit;

#[test]
fn bounded_native_ranges_preserve_offsets_zero_and_eof() {
    let tree = TempTree::new("range-bounds");
    let path = tree.path("file");
    fs::write(&path, b"abcdef").unwrap();
    for (offset, limit, expected) in [
        (0, 0, &b""[..]),
        (2, 3, &b"cde"[..]),
        (4, 99, &b"ef"[..]),
        (6, 3, &b""[..]),
        (99, 3, &b""[..]),
        (u64::MAX, 3, &b""[..]),
    ] {
        assert_eq!(
            block_on(NativeFileSystem.read_range_bounded(&path, offset, FileReadLimit::new(limit))).unwrap(),
            expected
        );
    }
}

#[test]
fn zero_and_past_end_native_ranges_still_validate_paths_and_kind() {
    let tree = TempTree::new("range-kind");
    for offset in [0, 99] {
        assert!(matches!(
            block_on(NativeFileSystem.read_range_bounded(&tree.path("missing"), offset, FileReadLimit::new(0))),
            Err(FsError::NotFound(_))
        ));
        assert!(matches!(
            block_on(NativeFileSystem.read_range_bounded(tree.root(), offset, FileReadLimit::new(0))),
            Err(FsError::WrongKind(_))
        ));
    }
}

#[cfg(unix)]
#[test]
fn bounded_native_range_resolves_links_and_rejects_dangling_links() {
    let tree = TempTree::new("range-link");
    fs::write(tree.path("actual"), b"abcdef").unwrap();
    std::os::unix::fs::symlink(tree.path("actual"), tree.path("link")).unwrap();
    std::os::unix::fs::symlink(tree.path("missing"), tree.path("dangling")).unwrap();
    assert_eq!(
        block_on(NativeFileSystem.read_range_bounded(&tree.path("link"), 2, FileReadLimit::new(2))).unwrap(),
        b"cd"
    );
    assert!(matches!(
        block_on(NativeFileSystem.read_range_bounded(&tree.path("dangling"), 0, FileReadLimit::new(0))),
        Err(FsError::NotFound(_))
    ));
}

#[cfg(unix)]
#[test]
fn bounded_native_range_rejects_a_fifo_without_waiting_for_a_writer() {
    let tree = TempTree::new("range-pipe");
    let path = tree.path("pipe");
    nix::unistd::mkfifo(&path, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let _ = sender.send(block_on(NativeFileSystem.read_range_bounded(
            &path,
            0,
            FileReadLimit::new(1),
        )));
    });
    assert!(matches!(
        receiver.recv_timeout(std::time::Duration::from_secs(2)).unwrap(),
        Err(FsError::WrongKind(_))
    ));
    reader.join().unwrap();
}
